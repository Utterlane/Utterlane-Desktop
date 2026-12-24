# SPDX-License-Identifier: Apache-2.0
"""Run offline Cargo batches, retain accepted bytes, and close registered targets."""
import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import uuid


RESERVE = 5 * 1024**3
SAMPLE_SECONDS = 1
SHA256 = re.compile(r"[0-9a-f]{64}")
BATCH_ID = re.compile(r"[0-9a-f]{32}")
VERSION = re.compile(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?")
PLATFORM = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)+")


class Refused(ValueError):
    pass


def no_redirect(path):
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise Refused(f"Symbolic link or reparse point: {path}")
    return info


def checked_path(path):
    path = Path(path).expanduser().absolute()
    if ".." in path.parts or path.anchor.startswith("\\\\"):
        raise Refused(f"Use a local path without parent traversal: {path}")
    for part in (*reversed(path.parents), path):
        try:
            no_redirect(part)
        except FileNotFoundError:
            break
    return path


def contains(parent, child):
    if child.is_relative_to(parent):
        return True
    try:
        parent_info = parent.stat()
    except FileNotFoundError:
        return False
    for ancestor in (child, *child.parents):
        try:
            if os.path.samestat(parent_info, ancestor.stat()):
                return True
        except FileNotFoundError:
            continue
    return False


def overlaps(first, second):
    if contains(first, second) or contains(second, first):
        return True
    # Proposed sibling roots may not exist yet; compare their spellings conservatively on case-folding hosts.
    if os.name == "nt" or sys.platform == "darwin":
        first, second = Path(str(first).casefold()), Path(str(second).casefold())
        return first.is_relative_to(second) or second.is_relative_to(first)
    return False


def git(cwd, *args):
    return subprocess.check_output(["git", *args], cwd=cwd).decode("utf-8").strip("\n")


def json_bytes(data):
    return (json.dumps(data, sort_keys=True, indent=2) + "\n").encode("utf-8")


def read_json(path):
    path = checked_path(path)
    if not stat.S_ISREG(no_redirect(path).st_mode):
        raise Refused(f"Expected a regular receipt: {path}")
    value = json.loads(path.read_bytes())
    if not isinstance(value, dict):
        raise Refused(f"Expected a JSON object: {path}")
    return value


def write_json(path, data):
    # A previous complete receipt remains readable if the producer is interrupted during a write.
    checked_path(path)
    staging = path.with_name(f".{uuid.uuid4().hex}.tmp")
    with staging.open("xb") as file:
        file.write(json_bytes(data))
        file.flush()
        os.fsync(file.fileno())
    staging.replace(path)


def now():
    return datetime.now(timezone.utc).isoformat()


@contextmanager
def coordinator(root):
    root = checked_path(root)
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = checked_path(root / ".lock")
    if lock.exists() and not stat.S_ISREG(no_redirect(lock).st_mode):
        raise Refused(f"Expected a regular coordinator file: {lock}")
    with lock.open("a+b") as file:
        try:
            if os.name == "nt":
                import msvcrt
                file.seek(0)
                msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as error:
            raise Refused(f"Coordinator busy or unavailable: {root}: {error}") from error
        yield  # Closing this descriptor releases the kernel lock, including on process exit.


def file_hash(path):
    path = checked_path(path)
    if not stat.S_ISREG(no_redirect(path).st_mode):
        raise Refused(f"Expected a regular file: {path}")
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def verify_hash(path, expected):
    if not SHA256.fullmatch(expected) or file_hash(path) != expected:
        raise Refused(f"SHA-256 mismatch: {path}")


def copy_bytes(source, destination):
    with source.open("rb") as input_file, destination.open("xb") as output_file:
        shutil.copyfileobj(input_file, output_file)
        output_file.flush()
        os.fsync(output_file.fileno())


def identity(path):
    info = no_redirect(path)
    if not stat.S_ISDIR(info.st_mode) or not info.st_ino:
        raise Refused(f"Cannot identify directory: {path}")
    return [info.st_dev, info.st_ino]


def existing_parent(path):
    while not path.exists():
        path = path.parent
    if not path.is_dir():
        raise Refused(f"Expected a directory: {path}")
    return path


def verify_disposable_tree(target, device):
    if os.path.ismount(target) or no_redirect(target).st_dev != device:
        raise Refused(f"Mounted or redirected build target: {target}")
    # Linux bind mounts may reuse the parent's device ID and evade ismount().
    if sys.platform == "linux":
        for line in Path("/proc/self/mountinfo").read_bytes().splitlines():
            mount = re.sub(rb"\\([0-7]{3})", lambda match: bytes([int(match[1], 8)]), line.split()[4])
            if Path(os.fsdecode(mount)).is_relative_to(target):
                raise Refused(f"Mounted filesystem under {target}: {os.fsdecode(mount)}")

    def unreadable(error):
        raise error

    for parent, directories, files in os.walk(target, followlinks=False, onerror=unreadable):
        if ("head" in {name.casefold() for name in files}
                and "objects" in {name.casefold() for name in directories}):
            raise Refused(f"Possible bare Git repository: {parent}")
        for name in (*directories, *files):
            entry = Path(parent) / name
            info = no_redirect(entry)
            if (name.casefold() == ".git" or info.st_dev != device or os.path.ismount(entry)
                    or not (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode))):
                raise Refused(f"Protected or unknown entry: {entry}")


def cargo_tools(cwd, toolchain):
    selector = ["+" + toolchain] if toolchain else []
    env = dict(os.environ, RUSTUP_AUTO_INSTALL="0")
    cargo = ["cargo", *selector]
    rustc = [os.environ["RUSTC"]] if os.environ.get("RUSTC") else ["rustc", *selector]
    versions = [
        subprocess.check_output([*command, "-Vv"], cwd=cwd, env=env, text=True).strip()
        for command in (cargo, rustc)
    ]
    return cargo, "\n".join(versions)


def cargo_configuration(checkout):
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    locations = [home if home.is_absolute() else checkout / home,
                 *(parent / ".cargo" for parent in (*checkout.parents, checkout))]
    fingerprints, custom_compiler = {}, bool(os.environ.get("CARGO_BUILD_RUSTC"))
    for directory in locations:
        for name in ("config", "config.toml"):
            path = directory / name
            if path.is_file():
                raw = path.read_bytes()
                config = tomllib.loads(raw.decode("utf-8"))
                fingerprints[str(path)] = hashlib.sha256(raw).hexdigest()
                custom_compiler |= bool(config.get("build", {}).get("rustc") or config.get("include"))
    return fingerprints, custom_compiler


def cargo_arguments(raw):
    args = raw[1:] if raw[:1] == ["--"] else raw
    if not args or args[0] not in ("build", "check", "test"):
        raise Refused("Pass a Cargo build, check or test invocation after --.")
    end = args.index("--") if "--" in args else len(args)
    cargo_only = args[1:end]
    for arg in cargo_only:
        if arg.split("=", 1)[0] in ("--target-dir", "--build-dir", "--out-dir", "--artifact-dir",
                                     "--config", "--lockfile-path"):
            raise Refused(f"Cargo output or configuration override is unsupported: {arg}")
        if arg.startswith(("-Z", "-C")):
            raise Refused(f"Cargo global override is unsupported: {arg}")
    cargo_only = [arg for arg in cargo_only if arg not in ("--locked", "--offline")]
    return [args[0], "--locked", "--offline", *cargo_only, *args[end:]]


class BuildStorage:
    def __init__(self, cwd, scratch, store):
        self.checkout = Path(git(cwd, "rev-parse", "--show-toplevel")).resolve()
        self.project = Path(git(cwd, "rev-parse", "--path-format=absolute", "--git-common-dir")).resolve()
        self.scratch, self.store = checked_path(scratch), checked_path(store)
        for label, path in (("scratch", self.scratch), ("store", self.store)):
            root = path.resolve()
            if root.parent == root.parent.parent:
                raise Refused(
                    f"{label} must stay below %TEMP%\\opencode (or the approved project default), "
                    f"not at a filesystem root: {path}"
                )
        checkouts = [Path(line[len("worktree "):]).resolve()
                     for line in git(cwd, "worktree", "list", "--porcelain", "-z").split("\0")
                     if line.startswith("worktree ")]
        if overlaps(self.scratch, self.store):
            raise Refused("The release store and scratch root must be separate.")
        if any(overlaps(path, checkout) for path in (self.scratch, self.store)
               for checkout in (*checkouts, self.project)):
            raise Refused("Scratch and the release store must be outside all registered checkouts and Git metadata.")
        self.writer = self.scratch / "writer.json"

    def load_batch(self, path):
        path = checked_path(path)
        lane, batch = path.parent.name, path.stem
        directory = self.scratch / "lanes" / lane
        if (path != directory / f"{batch}.json" or not SHA256.fullmatch(lane) or not BATCH_ID.fullmatch(batch)):
            raise Refused(f"Not a registered batch receipt path: {path}")
        data = read_json(path)
        if (data["schema"] != 1 or Path(data["project"]) != self.project
                or data["lane"] != lane or data["batch"] != batch
                or path != Path(data["receipt"]) or Path(data["target"]) != directory / batch):
            raise Refused(f"Receipt does not register this project's target: {path}")
        return data

    def verify_pins(self, data, removing):
        target = Path(data["target"])
        for path, digest in data["pins"]:
            path = checked_path(path)
            if removing and contains(target, path):
                raise Refused(f"Pinned path is inside the build target: {path}")
            verify_hash(path, digest)
        for receipt, digest in data["releases"].items():
            if digest is None:
                raise Refused(f"Register the promotion receipt again once it is available: {receipt}")
            verify_hash(receipt, digest)
            self.verify_release(receipt)

    def run(self, args):
        argv = cargo_arguments(args.cargo)
        manifest_flags = argv[1:argv.index("--")] if "--" in argv else argv[1:]
        for index, flag in enumerate(manifest_flags):
            if flag == "--manifest-path" or flag.startswith("--manifest-path="):
                value = flag.partition("=")[2] if "=" in flag else manifest_flags[index + 1]
                manifest = checked_path(self.checkout / value)
                if not contains(self.checkout, manifest) or not manifest.is_file():
                    raise Refused(f"Cargo manifest must be a file inside this checkout: {manifest}")
        cargo, versions = cargo_tools(self.checkout, args.toolchain)
        config, custom_compiler = cargo_configuration(self.checkout)
        if custom_compiler and not args.peak_bytes:
            raise Refused("Cargo configuration selects an unverified compiler or include; supply a fresh --peak-bytes.")
        environment = {key: value for key, value in os.environ.items()
                       if key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTDOC", "RUSTC_WRAPPER",
                                  "RUSTC_WORKSPACE_WRAPPER", "CARGO_HOME")
                       or key.startswith(("CARGO_PROFILE_", "CARGO_TARGET_", "CARGO_BUILD_"))
                       and key not in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")}
        key = [str(self.project), str(self.checkout), versions, args.toolchain, args.variant, argv, environment, config]
        lane = hashlib.sha256(json_bytes(key)).hexdigest()
        directory = checked_path(self.scratch / "lanes" / lane)
        peak_file = directory / "peak.json"
        self.check_writer()
        if args.dry_run and args.resume:
            self.resumable_batch(args, lane)
        admission = self.admission(directory, peak_file, args)
        if args.dry_run or not admission["admitted"]:
            return admission | {"lane": lane, "toolchain": versions}, int(not admission["admitted"])
        # A first refusal or dry run leaves no scratch directory. Recheck under the lock before allocation.
        with coordinator(self.scratch):
            self.check_writer()
            admission = self.admission(directory, peak_file, args)
            if not admission["admitted"]:
                return admission | {"lane": lane, "toolchain": versions}, 1
            return self.launch(args, cargo, argv, versions, lane, directory, admission, peak_file)

    def check_writer(self):
        if checked_path(self.writer).exists():
            raise Refused(f"Earlier Cargo writer has no recorded completion; reconcile {self.writer}.")

    @staticmethod
    def admission(directory, peak_file, args):
        parent = existing_parent(directory)
        historical = read_json(peak_file)["peak_budget_bytes"] if checked_path(peak_file).exists() else 0
        peak = max(args.peak_bytes or 0, historical)
        if not peak:
            raise Refused("New lane: provide --peak-bytes with a measured peak or a conservative seed.")
        free = shutil.disk_usage(parent).free
        required = peak + args.reserve_bytes
        return {
            "admitted": free >= required, "baseline_free_bytes": free, "required_free_bytes": required,
            "peak_budget_bytes": peak, "reserve_bytes": args.reserve_bytes,
            "volume_probe": str(parent), "volume_device": parent.stat().st_dev,
        }

    def resumable_batch(self, args, lane):
        data = self.load_batch(args.resume)
        if data["lane"] != lane or data["status"] != "retained intentionally" or not args.confirm_safe:
            raise Refused("Warm repeat requires a matching, intentionally retained, idle batch and --confirm-safe.")
        if data["releases"]:
            raise Refused("An accepted release is associated with this batch; use a new batch for its successor.")
        self.verify_pins(data, removing=True)
        target = checked_path(data["target"])
        if data["target_id"] != identity(target):
            raise Refused(f"Retained target identity changed: {target}")
        verify_disposable_tree(target, data["target_id"][0])
        return data, target

    def launch(self, args, cargo, argv, versions, lane, directory, admission, peak_file):
        if args.resume:
            data, target = self.resumable_batch(args, lane)
        else:
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            batch = uuid.uuid4().hex
            target = directory / batch
            data = {
                "schema": 1, "project": str(self.project), "checkout": str(self.checkout), "lane": lane,
                "batch": batch, "target": str(target), "target_id": None,
                "receipt": str(directory / f"{batch}.json"), "pins": [], "releases": {}, "runs": [],
            }
        receipt = Path(data["receipt"])
        temp = target / ".batch-tmp"
        run = admission | {
            "toolchain": versions, "variant": args.variant, "command": cargo + argv,
            "source_head": git(self.checkout, "rev-parse", "HEAD"), "started_at": now(),
            "temp": str(temp), "exit_code": None,
        }
        data["runs"].append(run)
        data.update(status="unresolved", reason="Cargo completion has not been recorded.")
        write_json(receipt, data)
        print(f"Cargo batch receipt: {receipt}", file=sys.stderr, flush=True)
        if not args.resume:
            target.mkdir(mode=0o700)
            data["target_id"] = identity(checked_path(target))
            write_json(receipt, data)
        if data["target_id"][0] != admission["volume_device"]:
            raise Refused(f"Target volume changed after admission: {target}")
        checked_path(temp).mkdir(exist_ok=True)
        env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_BUILD_TARGET_DIR=str(target),
                   CARGO_BUILD_BUILD_DIR=str(target),
                   CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0", TMP=str(temp), TEMP=str(temp), TMPDIR=str(temp))
        write_json(self.writer, {"receipt": str(receipt)})
        minimum = run["baseline_free_bytes"]
        # Keep stdout valid JSON for callers; Cargo's diagnostics and test output still reach the operator.
        with subprocess.Popen(cargo + argv, cwd=self.checkout, env=env, stdout=sys.__stderr__) as process:
            while True:
                try:
                    exit_code = process.wait(timeout=SAMPLE_SECONDS)
                except subprocess.TimeoutExpired:
                    minimum = min(minimum, shutil.disk_usage(target).free)
                else:
                    break
        free = shutil.disk_usage(target).free
        minimum = min(minimum, free)
        peak = run["baseline_free_bytes"] - minimum
        run.update(exit_code=exit_code, finished_at=now(), final_free_bytes=free,
                   minimum_free_bytes=minimum, observed_peak_bytes=peak)
        write_json(peak_file, {"peak_budget_bytes": max(peak, admission["peak_budget_bytes"])})
        data.update(status="open", reason="Cargo exited; close after checking evidence and consumers.")
        write_json(receipt, data)
        self.writer.unlink()
        return data | run, exit_code if exit_code >= 0 else 128 - exit_code

    def close(self, args):
        with coordinator(self.scratch):
            data = self.load_batch(args.receipt)
            receipt, target = Path(data["receipt"]), Path(data["target"])
            if data["status"] == "clean":
                if args.pin or args.release:
                    raise Refused("A clean batch cannot register new pins.")
                if checked_path(target).exists():
                    raise Refused(f"A path now exists at the closed target: {target}")
                self.verify_pins(data, removing=True)
                return data, 0
            if data["status"] == "removing" or data.get("removal_uncertain"):
                data.update(status="unresolved", removal_uncertain=True, checked_at=now(),
                            reason="A previous removal did not finish recording; reconcile without replaying it.")
                write_json(receipt, data)
                return data, 1
            for path, digest in args.pin:
                pin = [str(checked_path(path)), digest.lower()]
                if pin not in data["pins"]:
                    data["pins"].append(pin)
            try:
                for path, digest in args.release:
                    release = str(self.release_path(path))
                    expected = digest.lower()
                    previous = data["releases"].setdefault(release, None)
                    if previous is not None and previous != expected:
                        raise Refused(f"Release receipt is already pinned to another SHA-256: {release}")
                    verify_hash(release, expected)
                    self.verify_release(release)
                    data["releases"][release] = expected
                self.check_writer()
                if data["runs"][-1]["exit_code"] is None or identity(checked_path(target)) != data["target_id"]:
                    raise Refused(f"Target identity or writer exit is unverified: {target}")
                self.verify_pins(data, removing=not args.keep)
                if args.keep:
                    data.update(status="retained intentionally", reason=args.keep)
                else:
                    if not args.confirm_safe:
                        raise Refused("Removal requires --confirm-safe: exact target authorized, pins complete, consumers excluded.")
                    verify_disposable_tree(target, data["target_id"][0])
                    self.verify_pins(data, removing=True)
                    quarantine = target.with_name(f".removing-{uuid.uuid4().hex}")
                    data.update(status="removing", quarantine=str(quarantine),
                                reason="Removal has started; do not retry an uncertain deletion.")
                    write_json(receipt, data)
                    before = shutil.disk_usage(target.parent).free
                    if identity(checked_path(target)) != data["target_id"]:
                        raise Refused(f"Target identity changed before quarantine: {target}")
                    # Atomically detach the verified target from its reusable name. Recheck the object that was actually moved.
                    quarantine.mkdir(mode=0o700)
                    detached = quarantine / "target"
                    target.rename(detached)
                    if identity(checked_path(detached)) != data["target_id"]:
                        raise Refused(f"Unexpected directory moved into quarantine: {detached}")
                    verify_disposable_tree(detached, data["target_id"][0])
                    self.verify_pins(data, removing=True)
                    shutil.rmtree(detached)
                    quarantine.rmdir()
                    if checked_path(target).exists():
                        raise Refused(f"A path still exists at the original target: {target}")
                    self.verify_pins(data, removing=True)
                    del data["quarantine"]
                    data.update(status="clean", reason="Target absent and retained pins verified.",
                                close_free_delta_bytes=shutil.disk_usage(target.parent).free - before)
            except (OSError, ValueError, KeyError, TypeError) as error:
                data.update(removal_uncertain=data.get("status") == "removing",
                            status="unresolved", reason=str(error))
            data["checked_at"] = now()
            write_json(receipt, data)
            return data, int(data["status"] == "unresolved")

    def release_path(self, receipt):
        receipt = checked_path(receipt)
        if not receipt.is_relative_to(self.store) or receipt.name != "promotion.json":
            raise Refused(f"Not a promotion receipt in this release store: {receipt}")
        return receipt

    def verify_release(self, receipt):
        receipt = self.release_path(receipt)
        data = read_json(receipt)
        executable = checked_path(data["executable"])
        acceptance = checked_path(data["acceptance_receipt"])
        if (data["schema"] != 1 or not VERSION.fullmatch(data["version"]) or not PLATFORM.fullmatch(data["platform"])
                or not SHA256.fullmatch(data["sha256"]) or Path(data["receipt"]) != receipt
                or receipt != self.store / data["version"] / data["platform"] / data["sha256"] / "promotion.json"
                or executable.parent != receipt.parent or acceptance != receipt.with_name("acceptance-receipt")):
            raise Refused(f"Invalid promotion receipt: {receipt}")
        verify_hash(executable, data["sha256"])
        verify_hash(acceptance, data["acceptance_sha256"])
        return data

    def register_release(self, path, receipt, digest):
        lanes = self.scratch / "lanes"
        if contains(lanes, path):
            if not path.is_relative_to(lanes):
                raise Refused(f"Use the exact batch target spelling when promoting from scratch: {path}")
            lane, batch, *_ = path.relative_to(lanes).parts
            data = self.load_batch(lanes / lane / f"{batch}.json")
            if identity(checked_path(data["target"])) != data["target_id"]:
                raise Refused(f"Release source batch identity changed: {path}")
            previous = data["releases"].get(str(receipt))
            if previous is None:
                data["releases"][str(receipt)] = digest
                write_json(Path(data["receipt"]), data)
            elif previous != digest:
                raise Refused(f"Promotion receipt differs from the one already pinned by this batch: {receipt}")

    def promote(self, args):
        source, acceptance = checked_path(args.executable), checked_path(args.acceptance_receipt)
        digest = args.sha256.lower()
        if not VERSION.fullmatch(args.version) or not PLATFORM.fullmatch(args.platform):
            raise Refused("Use a version such as 0.29.5 and a platform such as windows-x64.")
        if source.name.casefold() in ("promotion.json", "acceptance-receipt"):
            raise Refused(f"Executable name conflicts with release store metadata: {source.name}")
        with coordinator(self.scratch):
            self.check_writer()
            verify_hash(source, digest)
            evidence_digest = file_hash(acceptance)
            with coordinator(self.store):
                folder = checked_path(self.store / args.version / args.platform / digest)
                receipt = folder / "promotion.json"
                if folder.exists():
                    existing = self.verify_release(receipt)
                    if existing["acceptance_sha256"] != evidence_digest or Path(existing["executable"]).name != source.name:
                        raise Refused(f"Release already has a different acceptance receipt or executable name: {folder}")
                    receipt_digest = file_hash(receipt)
                    self.register_release(source, receipt, receipt_digest)
                    self.register_release(acceptance, receipt, receipt_digest)
                    return existing | {"receipt_sha256": receipt_digest}, 0
                data = {
                    "schema": 1, "version": args.version, "platform": args.platform, "sha256": digest,
                    "acceptance_sha256": evidence_digest, "executable": str(folder / source.name),
                    "acceptance_receipt": str(folder / "acceptance-receipt"), "receipt": str(receipt),
                    "original_executable": str(source), "original_acceptance_receipt": str(acceptance),
                }
                # Persist a stable receipt digest before copying so interruption cannot leave the batch unguarded.
                receipt_digest = hashlib.sha256(json_bytes(data)).hexdigest()
                self.register_release(source, receipt, receipt_digest)
                self.register_release(acceptance, receipt, receipt_digest)
                folder.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                with tempfile.TemporaryDirectory(prefix=".pending-", dir=folder.parent) as stage:
                    staged = Path(stage)
                    executable = staged / source.name
                    evidence = staged / "acceptance-receipt"
                    copy_bytes(source, executable)
                    if os.name == "posix":
                        shutil.copymode(source, executable)
                    copy_bytes(acceptance, evidence)
                    verify_hash(executable, digest)
                    verify_hash(evidence, evidence_digest)
                    write_json(staged / receipt.name, data)
                    staged.rename(folder)
                return self.verify_release(receipt) | {"receipt_sha256": receipt_digest}, 0


def positive_bytes(value):
    value = int(value)
    if value < 1:
        raise argparse.ArgumentTypeError("must be a positive number of bytes")
    return value


def default_roots():
    home = Path.home()
    if os.name == "nt":
        base = Path(os.environ.get("LOCALAPPDATA", home / "AppData" / "Local")) / "UtterlaneDesktop"
        return base / "build-scratch", base / "release-store"
    if sys.platform == "darwin":
        return (home / "Library/Caches/UtterlaneDesktop/build-scratch",
                home / "Library/Application Support/UtterlaneDesktop/release-store")
    return (Path(os.environ.get("XDG_CACHE_HOME", home / ".cache")) / "utterlane-desktop/build-scratch",
            Path(os.environ.get("XDG_DATA_HOME", home / ".local/share")) / "utterlane-desktop/release-store")


def main(argv=None, cwd=None):
    parser = argparse.ArgumentParser(description=__doc__)
    scratch, store = default_roots()
    parser.add_argument("--scratch", type=Path, default=scratch)
    parser.add_argument("--store", type=Path, default=store)
    commands = parser.add_subparsers(dest="action", required=True)
    run = commands.add_parser("run", help="preflight and run a locked, offline Cargo batch")
    run.add_argument("--dry-run", action="store_true")
    run.add_argument("--peak-bytes", type=positive_bytes)
    run.add_argument("--reserve-bytes", type=positive_bytes, default=RESERVE)
    run.add_argument("--toolchain")
    run.add_argument("--variant", default="default")
    run.add_argument("--resume", type=Path)
    run.add_argument("--confirm-safe", action="store_true")
    run.add_argument("cargo", nargs=argparse.REMAINDER)
    close = commands.add_parser("close", help="check the receipt and retain or remove its exact target")
    close.add_argument("receipt", type=Path)
    close.add_argument("--pin", nargs=2, action="append", default=[], metavar=("PATH", "SHA256"))
    close.add_argument("--release", nargs=2, action="append", default=[], metavar=("PROMOTION_RECEIPT", "SHA256"))
    intent = close.add_mutually_exclusive_group()
    intent.add_argument("--keep", metavar="REASON")
    intent.add_argument("--confirm-safe", action="store_true")
    promote = commands.add_parser("promote", help="retain the exact accepted executable and its receipt")
    promote.add_argument("version")
    promote.add_argument("platform")
    promote.add_argument("executable", type=Path)
    promote.add_argument("acceptance_receipt", type=Path)
    promote.add_argument("--sha256", required=True)
    args = parser.parse_args(argv)
    try:
        storage = BuildStorage(cwd or Path.cwd(), args.scratch, args.store)
        result, status = getattr(storage, args.action)(args)
        print(json.dumps(result, indent=2))
        return status
    except (OSError, ValueError, KeyError, IndexError, TypeError, subprocess.CalledProcessError) as error:
        print(f"build scratch: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
