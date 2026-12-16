"""Interleaved Meeting V2 measurement with a strict 20 x 15 s host gate.

This is a test-only wrapper around the committed ``scripts/measure_meeting.py``.
It never rebuilds or changes the product. Every trial runs the pinned staged
witness with four ASR threads and the same Q8_0 speech model; the labels-on arm
also receives the Q8_0 speaker model.

The wrapper deliberately separates two ideas that the earlier gate conflated:

* admission is strict: 20 consecutive ~15 s scans must each show no process
  above 0.65 logical cores and no build/test/Utterlane/emulator instance;
* a trial is never excluded merely because unrelated background load appeared
  while it ran. Only a harness failure or a failed correctness check excludes a
  trial, and the receipt says which.

Any qemu or LDPlayer instance seen at any point invalidates the whole job. The
allowed long-running ``Ld9BoxSVC.exe`` service does not match the instance
patterns. Nothing here starts an emulator.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import runpy
import shutil
import statistics
import sys
import threading
import time

import psutil


GATE_SCANS = 20
GATE_INTERVAL_S = 15.0
HOT_CORES = 0.65
THREADS = 4
TARGET_PAIRS = 4
MAX_PAIRS = 6
FIXTURE_FRAMES = 1_132_800

# Process names that belong to the pinned staging directory. They are the
# measured workload, not background contention, while a trial is running.
BENCHMARK_NAMES = frozenset({
    "meeting-v2-witness.exe",
    "utterlane-speech-worker.exe",
    "utterlane-speaker-stream.exe",
    "crispasr.exe",
})

# Exact companion bytes recorded for the staged witness. The executable hash is
# checked separately; these keep "same witness bytes" true for the worker DLLs.
BUNDLE_PINS = {
    "crispasr.dll": "62f8288cc87c9b726094b6bc7da709ea29ce703204597a4f796222e8f5f6b19c",
    "crispasr.exe": "4785f95020e06edb492e3edec9d57e46444f0c7fa3f610e94da0d54db19797df",
    "ggml-base.dll": "cea206584ebfa37261e8c64b4e89ce5051340fa166eea8581797e2bf03f36e5a",
    "ggml-cpu.dll": "a365f0efac0ad4d1fabf83e2985845b5b172f497b858f05af9373294920238fa",
    "ggml.dll": "8b231ef618d505d1d2a1df6554078e77cbb009238028b5045ef9e4dde16877d4",
    "LICENSE.txt": "aa918fb53ff1948e12cdae8136e045210fb6db222a1f6f0c14bad48e6de2100e",
    "msvcp140.dll": "7c26614e1d733892c2deac7e245ce115504b1d80592dd0a01b08e3e5a55f89ca",
    "THIRD_PARTY_NOTICES.txt": "57ce6c4c433489e76ed9e85b425a1f085a2e3d126d628dc60f9e4d4303b18ae0",
    "utterlane-speaker-stream.exe": "e3f5737085540a9125e65bdc46f929a2b302de0af626d815629e30cd5a873d74",
    "utterlane-speech-worker.exe": "d56380b1c93d90c6d0908bd567d09c193d17563ddfe328029e0563a6888eadae",
    "vcomp140.dll": "95d4ce4a6802d1e18b5e0e1722cc30ea72ca7e033f83828f05c0b7b993fe7cbf",
    "vcruntime140.dll": "d1f4225df2cd877dbf130d5668a021dce3f94118455ff5ec952061c30afc9ce7",
    "vcruntime140_1.dll": "a7146c08f89fe5b04541ab507cdb59ff7b44534d4ba3c668a426c6450a03434e",
}

# A qemu/LDPlayer *instance* invalidates the job. Ld9BoxSVC.exe is the
# long-running service and deliberately does not match any pattern.
EMULATOR_PATTERNS = (
    "qemu-system",
    "ld9boxheadless",
    "ldvboxheadless",
    "dnplayer",
    "genymotion",
    "emulator",
)

DELTA_FIELDS = (
    "wall_ms",
    "process_wall_ms",
    "first_plain_ms",
    "first_accepted_label_ms",
    "stop_to_plain_ms",
    "stop_to_labels_ms",
    "cpu_seconds_sampled",
    "peak_summed_rss_mib",
    "decoder_requests",
    "decode_p50_ms",
    "decode_p95_ms",
)


def utc() -> str:
    return datetime.now(timezone.utc).isoformat()


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_json(path: Path, value) -> None:
    staging = path.with_suffix(path.suffix + ".part")
    staging.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    staging.replace(path)


def append_jsonl(path: Path, value) -> None:
    with path.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(value) + "\n")


class HostSampler:
    """Strict host sampler with a fast name scan and a 15 s CPU delta.

    ``psutil`` process CPU snapshots are expensive on this Windows host (about
    2.6 s for the full process table), while a name-only scan is about 13 ms
    after its first call. The gate therefore checks names and command lines
    every second through the historical Phase 1 regexes, and measures each
    process's CPU once over the whole scan interval. That keeps the scan close
    to its nominal duration and preserves the 0.65-core and named-process
    rules.
    """

    def __init__(self, watch_module: dict):
        self.lock = threading.Lock()
        self.own_pid = os.getpid()
        self.test_process = watch_module["TEST_PROCESS"]
        self.rust_suite = watch_module["RUST_SUITE"]
        self.build_command = watch_module["BUILD_COMMAND"]

    def _cpu_snapshot(self):
        rows = {}
        now = time.monotonic()
        for proc in psutil.process_iter(["pid", "name", "create_time", "cpu_times"], ad_value=None):
            pid = proc.info["pid"]
            if pid in (0, 4) or pid == self.own_pid:
                continue
            name = proc.info["name"] or ""
            if name.lower() in ("system idle process", "system"):
                continue
            cpu = proc.info["cpu_times"]
            created = proc.info["create_time"]
            if cpu is None or created is None:
                continue
            rows[(pid, created)] = (name, cpu.user + cpu.system, created)
        return rows, now

    @staticmethod
    def _emulator_hits(names):
        hits = []
        for name in names:
            low = name.lower()
            if any(pattern in low for pattern in EMULATOR_PATTERNS):
                hits.append(name)
        return sorted(set(hits))

    def _fast_scan(self, exclude_benchmark: bool):
        named = {}
        emulator = set()
        for proc in psutil.process_iter(["pid", "name"], ad_value=None):
            pid = proc.info["pid"]
            name = proc.info["name"] or ""
            if pid in (0, 4) or pid == self.own_pid:
                continue
            low = name.lower()
            if low in ("system idle process", "system"):
                continue
            if exclude_benchmark and low in BENCHMARK_NAMES:
                continue
            if any(pattern in low for pattern in EMULATOR_PATTERNS):
                emulator.add(name)
            if self.test_process.fullmatch(name) or self.rust_suite.search(name):
                named[(name, pid)] = {
                    "name": name, "pid": pid,
                    "classification": "build/test/Utterlane process",
                }
            elif low in ("python.exe", "python3.exe", "pwsh.exe", "powershell.exe",
                         "cmd.exe", "node.exe", "wsl.exe", "bash.exe"):
                try:
                    command = " ".join(psutil.Process(pid).cmdline())
                except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
                    continue
                match = self.build_command.search(command)
                if match and "phase1-long-run.py" not in command:
                    named[(name, pid)] = {
                        "name": name, "pid": pid,
                        "classification": "GUI/build/test command",
                        "matched_indicator": (match[0] if not match[0].lower().startswith("cargo")
                                              else "cargo build/test/check/run"),
                    }
        return named, sorted(emulator)

    def cpu_scan(self, interval_s: float, exclude_benchmark: bool = False):
        """Measure one interval and return a scan row with 0.65-core findings."""
        with self.lock:
            psutil.cpu_percent()  # reset the host utilization window
        started = time.monotonic()
        before, before_at = self._cpu_snapshot()
        named = {}
        emulator = set()
        while True:
            now = time.monotonic()
            remaining = started + interval_s - now
            if remaining <= 0:
                break
            time.sleep(min(1.0, remaining))
            found_named, found_emulator = self._fast_scan(exclude_benchmark)
            named.update(found_named)
            emulator.update(found_emulator)
        after, after_at = self._cpu_snapshot()
        finished = time.monotonic()
        with self.lock:
            host_cpu = psutil.cpu_percent()
        window = max(0.001, after_at - before_at)
        hot = []
        for key in before.keys() & after.keys():
            name = after[key][0]
            if exclude_benchmark and name.lower() in BENCHMARK_NAMES:
                continue
            cores = max(0.0, after[key][1] - before[key][1]) / window
            if cores > HOT_CORES:
                hot.append({"name": name, "pid": key[0], "cores": round(cores, 4),
                            "observed_s": round(window, 2)})
        for key in after.keys() - before.keys():
            name, cpu_total, created = after[key]
            if exclude_benchmark and name.lower() in BENCHMARK_NAMES:
                continue
            age = time.time() - created
            if age <= interval_s + 1.0:
                cores = max(0.0, cpu_total) / max(0.1, age)
                if cores > HOT_CORES:
                    hot.append({"name": name, "pid": key[0], "cores": round(cores, 4),
                                "observed_s": round(max(0.1, age), 2)})
        hot.sort(key=lambda row: (-row["cores"], row["pid"]))
        named_rows = sorted(named.values(), key=lambda row: (row["name"], row["pid"]))
        return {
            "kind": "cpu",
            "utc": utc(),
            "elapsed_s": round(finished - started, 3),
            "window_s": round(window, 3),
            "cpu_pct": host_cpu,
            "hot": hot,
            "named": named_rows,
            "emulator": sorted(emulator),
            "clear": not hot and not named_rows and not emulator,
        }

    def fast_scan(self, exclude_benchmark: bool = False):
        with self.lock:
            host_cpu = psutil.cpu_percent()
        named, emulator = self._fast_scan(exclude_benchmark)
        named_rows = sorted(named.values(), key=lambda row: (row["name"], row["pid"]))
        return {
            "kind": "fast",
            "utc": utc(),
            "elapsed_s": 0.0,
            "window_s": 0.0,
            "cpu_pct": host_cpu,
            "hot": [],
            "named": named_rows,
            "emulator": emulator,
            "clear": not named_rows and not emulator,
        }

    def check(self, interval_s: float, exclude_benchmark: bool = False):
        return self.cpu_scan(interval_s, exclude_benchmark=exclude_benchmark)


class TrialMonitor(threading.Thread):
    """Host sampler used only while a measured trial runs.

    A 1 s name/emulator check runs continuously. Every ~8 s it also takes a
    full CPU-delta scan, which is the only row type that can report a process
    above 0.65 cores during the trial.
    """

    def __init__(self, sampler: HostSampler, interval_s: float = 1.0, cpu_interval_s: float = 8.0):
        super().__init__(name="trial-host-monitor", daemon=True)
        self.sampler = sampler
        self.interval_s = interval_s
        self.cpu_interval_s = cpu_interval_s
        self.stop_event = threading.Event()
        self.rows = []

    def run(self):
        next_cpu = time.monotonic() + self.cpu_interval_s
        while not self.stop_event.is_set():
            if time.monotonic() >= next_cpu:
                row = self.sampler.cpu_scan(self.cpu_interval_s, exclude_benchmark=True)
                next_cpu = time.monotonic() + self.cpu_interval_s
            else:
                row = self.sampler.fast_scan(exclude_benchmark=True)
                time.sleep(self.interval_s)
            self.rows.append(row)

    def stop(self):
        self.stop_event.set()
        self.join(timeout=30)


def benchmark_processes():
    rows = []
    for proc in psutil.process_iter(["pid", "name", "create_time"], ad_value=None):
        name = (proc.info["name"] or "").lower()
        if name in BENCHMARK_NAMES:
            rows.append({"pid": proc.info["pid"], "name": proc.info["name"],
                         "create_time": proc.info["create_time"]})
    return rows


def terminate_lingering(started_epoch: float):
    """Kill only staged benchmark binaries created for this trial, then verify."""
    killed = []
    for proc in psutil.process_iter(["pid", "name", "create_time"], ad_value=None):
        name = (proc.info["name"] or "").lower()
        created = proc.info["create_time"]
        if name not in BENCHMARK_NAMES or created is None or created < started_epoch - 5:
            continue
        try:
            psutil.Process(proc.info["pid"]).kill()
            killed.append({"pid": proc.info["pid"], "name": proc.info["name"]})
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            pass
    time.sleep(0.5)
    return killed, benchmark_processes()


def deltas(off, on):
    result = {}
    for field in DELTA_FIELDS:
        left = off.get(field)
        right = on.get(field)
        result[field] = right - left if left is not None and right is not None else None
    return result


def median_deltas(pairs):
    result = {}
    for field in DELTA_FIELDS:
        values = [pair["delta_on_minus_off"][field] for pair in pairs
                  if pair.get("status") == "included" and pair.get("delta_on_minus_off", {}).get(field) is not None]
        result[field] = {
            "median": statistics.median(values) if values else None,
            "n": len(values),
        }
    return result


def write_markdown_tables(receipt, path: Path):
    lines = ["# Interleaved Meeting V2 receipt", ""]
    lines.append(f"Status: `{receipt['status']}`")
    lines.append("")
    lines.append("## Trials")
    lines.append("")
    lines.append("| # | Arm | Pair | Order | Wall s | First plain s | First accepted label s | Stop→plain s | Stop→labels s | CPU s | Peak RSS MiB | Requests | p50 ms | p95 ms |")
    lines.append("|---:|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for index, trial in enumerate(receipt["trials"], 1):
        sample = trial.get("sample") or {}
        def value(key, digits=3):
            item = sample.get(key)
            return "missing" if item is None else f"{item / 1000:.{digits}f}" if key.endswith("_ms") and digits else item
        accepted = sample.get("first_accepted_label_ms")
        lines.append(
            f"| {index} | {trial['arm']} | {trial.get('pair', '')} | {trial.get('order', '')} | "
            f"{value('wall_ms', 3) if sample.get('wall_ms') is not None else ''} | "
            f"{value('first_plain_ms', 3) if sample.get('first_plain_ms') is not None else ''} | "
            f"{'missing' if accepted is None else f'{accepted / 1000:.3f}'} | "
            f"{value('stop_to_plain_ms', 3) if sample.get('stop_to_plain_ms') is not None else ''} | "
            f"{value('stop_to_labels_ms', 3) if sample.get('stop_to_labels_ms') is not None else '—'} | "
            f"{sample.get('cpu_seconds_sampled', '')} | {sample.get('peak_summed_rss_mib', '')} | "
            f"{sample.get('decoder_requests', '')} | {sample.get('decode_p50_ms', '')} | {sample.get('decode_p95_ms', '')} |"
        )
    lines.append("")
    lines.append("## Pairs")
    lines.append("")
    lines.append("| Pair | Status | Δ wall ms | Δ first plain ms | Δ accepted label ms | Δ Stop→plain ms | Δ CPU s | Δ peak RSS MiB | Δ requests | Δ p50 ms | Δ p95 ms |")
    lines.append("|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for pair in receipt["pairs"]:
        delta = pair.get("delta_on_minus_off") or {}
        def d(key):
            item = delta.get(key)
            return "n/a" if item is None else f"{item:.3f}"
        lines.append(
            f"| {pair['pair']} | {pair['status']} | {d('wall_ms')} | {d('first_plain_ms')} | "
            f"{d('first_accepted_label_ms')} | {d('stop_to_plain_ms')} | {d('cpu_seconds_sampled')} | "
            f"{d('peak_summed_rss_mib')} | {d('decoder_requests')} | {d('decode_p50_ms')} | {d('decode_p95_ms')} |"
        )
    lines.append("")
    lines.append("## Median paired deltas (labels-on minus labels-off)")
    lines.append("")
    lines.append("| Metric | Median | n |")
    lines.append("|---|---:|---:|")
    for field, row in receipt.get("median_delta_on_minus_off", {}).items():
        lines.append(f"| {field} | {row['median']} | {row['n']} |")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    base = Path(os.environ["LOCALAPPDATA"]) / "Temp/opencode"
    models = Path(os.environ["LOCALAPPDATA"]) / "Utterlane Desktop/models"
    parser.add_argument("--exe", type=Path, default=base / "utterlane-meeting-v2-witness-stage-review-20261206/meeting-v2-witness.exe")
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--speech-model", type=Path, default=models / "parakeet-ultra-q8_0.gguf")
    parser.add_argument("--speaker-model", type=Path, default=models / "Nemotron-3-Diarization.q8_0.gguf")
    parser.add_argument("--out", type=Path, default=base / "utterlane-meeting-v2-interleaved-20261206-r2")
    parser.add_argument("--gate-deadline", type=float, default=2700.0)
    parser.add_argument("--strict-deadline", type=float, default=1800.0)
    parser.add_argument("--gate-interval", type=float, default=GATE_INTERVAL_S)
    parser.add_argument("--gate-scans", type=int, default=GATE_SCANS)
    parser.add_argument("--stop-after-gate", action="store_true")
    parser.add_argument("--pairs", type=int, default=TARGET_PAIRS)
    parser.add_argument("--max-pairs", type=int, default=MAX_PAIRS)
    args = parser.parse_args()

    exe = args.exe.resolve(strict=True)
    fixture = args.fixture.resolve(strict=True)
    speech = args.speech_model.resolve(strict=True)
    speaker = args.speaker_model.resolve(strict=True)
    runner_path = Path(__file__).with_name("measure_meeting.py").resolve(strict=True)
    watcher_path = base / "phase1-long-run.py"
    runner = runpy.run_path(str(runner_path))
    watcher_module = runpy.run_path(str(watcher_path))
    out = args.out.resolve()
    out.mkdir()
    command = [str(exe), "--ignored", "--exact", "measure_live_meeting_pair", "--test-threads=1", "--nocapture"]

    pins = {
        exe: "0b3c1bad128252d67c110089b260965331dcce72aeff13332212fc59f9bb3c78",
        speech: "ebf1186c3dc7e77f71877a5380a73e39d5c0aaf5cb55e65e56b077b1b2aacef1",
        speaker: "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1",
        fixture: "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c",
        runner_path: "f09cfe0327a30649b8e2637c99221a8b85f2d941c441c57f4fae9ca427571942",
        watcher_path: "45e6fb2d8808e63c3cc8598ecca130b5cec17afcefc912c4c8b512056383a724",
    }
    for path, expected in pins.items():
        observed = sha256(path)
        if observed != expected:
            raise RuntimeError(f"Pin differs for {path}: {observed}")
    bundle = exe.parent / "crispasr"
    bundle_hashes = {}
    for name, expected in BUNDLE_PINS.items():
        path = bundle / name
        observed = sha256(path)
        bundle_hashes[str(path)] = observed
        if observed != expected:
            raise RuntimeError(f"Bundle pin differs for {path}: {observed}")
    wrapper_path = Path(__file__).resolve(strict=True)

    receipt = {
        "status": "starting",
        "utc": utc(),
        "host": platform.platform(),
        "cpu": platform.processor(),
        "logical_cpus": psutil.cpu_count(),
        "ram_bytes": psutil.virtual_memory().total,
        "free_bytes": shutil.disk_usage(out).free,
        "psutil": psutil.__version__,
        "python": platform.python_version(),
        "cwd": str(Path.cwd()),
        "command": command,
        "wrapper_command": [sys.executable, "-B", str(wrapper_path)],
        "sha256": {str(path): sha256(path) for path in [*pins, wrapper_path]},
        "bundle_sha256": bundle_hashes,
        "gate": {
            "scans": [], "blocking_scans": [], "admission": None,
            "interval_s": args.gate_interval, "required_scans": args.gate_scans,
            "deadline_s": args.gate_deadline,
        },
        "host_check_before": None,
        "trials": [],
        "pairs": [],
        "median_delta_on_minus_off": {},
        "host_check_after": None,
        "strict": {"status": "not-started", "scans": [], "blocking_scans": [], "trials": [], "pair": None},
        "emulator_seen": False,
        "invalid_reason": None,
    }
    save = lambda: write_json(out / "metrics.json", receipt)
    save()

    sampler = HostSampler(watcher_module)

    def note_emulator(where, rows):
        hits = sorted({name for row in rows for name in row.get("emulator", [])})
        if hits:
            receipt["emulator_seen"] = True
            receipt["invalid_reason"] = f"emulator instance during {where}: {hits}"
            receipt["status"] = "invalid-emulator"
            save()
            print(f"INVALID: emulator instance during {where}: {hits}", flush=True)
            return True
        return False

    def gate_phase(label, deadline_s, phase_key):
        started = time.monotonic()
        streak = 0
        scans = receipt[phase_key]["scans"]
        while True:
            scan = sampler.cpu_scan(args.gate_interval, exclude_benchmark=False)
            scan["scan"] = len(scans) + 1
            scan["consecutive_clear"] = streak + 1 if scan["clear"] else 0
            scans.append(scan)
            streak = scan["consecutive_clear"]
            append_jsonl(out / f"{phase_key}-scans.jsonl", scan)
            print(json.dumps({k: scan[k] for k in ("scan", "elapsed_s", "cpu_pct", "clear", "consecutive_clear")})
                  + (f" hot={scan['hot']}" if scan["hot"] else "")
                  + (f" named={scan['named']}" if scan["named"] else "")
                  + (f" emulator={scan['emulator']}" if scan["emulator"] else ""), flush=True)
            if note_emulator(label, [scan]):
                return "invalid-emulator", None
            if not scan["clear"]:
                receipt[phase_key]["blocking_scans"].append(scan)
            if streak >= args.gate_scans:
                return "quiet", scan
            if time.monotonic() - started >= deadline_s:
                return "blocked", None

    def run_trial(index, pair_number, order, mode):
        name = f"pair-{pair_number:02d}-trial-{index:02d}-{mode}"
        scratch = out / name
        scratch.mkdir()
        env = {
            "TEMP": str(scratch), "TMP": str(scratch), "TMPDIR": str(scratch),
            "UTTERLANE_BENCH_LABELS": mode, "UTTERLANE_BENCH_THREADS": str(THREADS),
            "UTTERLANE_TEST_CRISPASR": str(exe.parent / "crispasr/crispasr.exe"),
            "UTTERLANE_TEST_MULTISPEAKER_WAV": str(fixture), "UTTERLANE_TEST_GGUF": str(speech),
        }
        if mode == "on":
            env["UTTERLANE_TEST_SPEAKER_GGUF"] = str(speaker)
        common = {key: value for key, value in os.environ.items()
                  if not key.upper().startswith(("UTTERLANE_TEST_", "UTTERLANE_BENCH_"))}
        trial = {
            "name": name, "pair": pair_number, "order": order, "arm": mode,
            "host_before": sampler.check(2.0, exclude_benchmark=True),
            "host_samples": [], "status": "started",
        }
        receipt["trials"].append(trial)
        save()
        if note_emulator(name + " before trial", [trial["host_before"]]):
            trial["status"] = "invalid-emulator"
            return trial
        monitor = TrialMonitor(sampler)
        monitor.start()
        trial_started_epoch = time.time()
        try:
            sample = runner["trial"](command, dict(common, **env), out / f"{name}.log", None, [])
            if ("utterlane-speaker-stream.exe" in sample["observed_children"]) != (mode == "on"):
                raise ValueError(f"{name}: speaker process did not match selected mode")
            if (sample["labels"], sample["threads"], sample["fixture_frames"]) != (mode, THREADS, FIXTURE_FRAMES):
                raise ValueError(f"{name}: wrong mode, thread count or fixture frame count")
            trial["sample"] = sample
            trial["status"] = "completed"
        except Exception as error:
            trial["status"] = "excluded-harness"
            trial["error"] = str(error)
        finally:
            monitor.stop()
            trial["host_samples"] = monitor.rows
            trial["host_after"] = sampler.check(2.0, exclude_benchmark=True)
        if note_emulator(name, trial["host_samples"] + [trial["host_after"]]):
            trial["status"] = "invalid-emulator"
            save()
            return trial
        killed, lingering = terminate_lingering(trial_started_epoch)
        if killed or lingering:
            trial["status"] = "excluded-harness"
            trial["error"] = f"lingering benchmark processes: killed={killed} remaining={lingering}"
        save()
        print(f"{name}: {trial['status']}" + (f" ({trial.get('error')})" if trial.get("error") else ""), flush=True)
        return trial

    try:
        print(f"Starting strict {args.gate_scans} x {args.gate_interval:g} s admission gate", flush=True)
        gate_status, admission = gate_phase("gate", args.gate_deadline, "gate")
        if gate_status == "invalid-emulator":
            save()
            return 4
        if gate_status != "quiet":
            receipt["status"] = "blocked-admission"
            receipt["gate"]["result"] = gate_status
            save()
            return 3
        receipt["gate"]["admission"] = admission
        receipt["host_check_before"] = sampler.check(2.0, exclude_benchmark=False)
        save()
        if not receipt["host_check_before"]["clear"]:
            receipt["status"] = "blocked-admission"
            receipt["gate"]["result"] = "pre-run check not clear"
            receipt["gate"]["blocking_scans"].append(receipt["host_check_before"])
            save()
            return 3
        print(f"Admitted on gate scan {admission['scan']}", flush=True)
        if args.stop_after_gate:
            receipt["status"] = "gate-passed"
            save()
            return 0

        target = max(1, args.pairs)
        max_pairs = max(target, args.max_pairs)
        position = 0
        for pair_number in range(1, max_pairs + 1):
            order = ("off", "on") if pair_number % 2 else ("on", "off")
            runs = {}
            for mode in order:
                position += 1
                trial = run_trial(position, pair_number, position, mode)
                runs[mode] = trial
                if receipt["emulator_seen"]:
                    break
            if receipt["emulator_seen"]:
                receipt["status"] = "invalid-emulator"
                save()
                return 4
            pair = {"pair": pair_number, "order": list(order), "status": "excluded", "reason": ""}
            off, on = runs.get("off"), runs.get("on")
            if not off or not on or off["status"] != "completed" or on["status"] != "completed":
                reasons = []
                for arm in (off, on):
                    if arm and arm["status"] != "completed":
                        reasons.append(f"{arm['name']}: {arm['status']}: {arm.get('error', '')}")
                    elif arm is None:
                        reasons.append("missing arm")
                pair["reason"] = "; ".join(reasons)
            else:
                try:
                    runner["verify_pair"](off["sample"], on["sample"])
                    pair["status"] = "included"
                    pair["delta_on_minus_off"] = deltas(off["sample"], on["sample"])
                except ValueError as error:
                    pair["status"] = "excluded"
                    pair["reason"] = f"correctness: {error}"
            receipt["pairs"].append(pair)
            save()
            included = sum(row["status"] == "included" for row in receipt["pairs"])
            print(f"Pair {pair_number}: {pair['status']} ({included}/{target} included) {pair.get('reason', '')}", flush=True)
            if included >= target:
                break
        included = sum(row["status"] == "included" for row in receipt["pairs"])
        receipt["median_delta_on_minus_off"] = median_deltas(receipt["pairs"])
        receipt["host_check_after"] = sampler.check(3.0, exclude_benchmark=False)
        save()
        if note_emulator("post-run check", [receipt["host_check_after"]]):
            return 4
        if included < target:
            receipt["status"] = "insufficient-correct-pairs"
            save()
            return 3
        receipt["status"] = "relative-complete"
        save()
        print(f"Relative phase complete: {included} included pairs", flush=True)

        print("Starting strict quiet window for the absolute pair", flush=True)
        strict_status, strict_admission = gate_phase("strict", args.strict_deadline, "strict")
        if strict_status == "invalid-emulator":
            return 4
        if strict_status != "quiet":
            receipt["strict"]["status"] = "pending-no-window"
            receipt["status"] = "relative-complete"
            save()
            print(f"Strict pair pending: no 20-scan window; "
                  f"{len(receipt['strict']['blocking_scans'])} blocking scans", flush=True)
            return 0
        receipt["strict"]["admission"] = strict_admission
        save()
        strict_runs = {}
        for mode in ("off", "on"):
            trial = run_trial(100 + (0 if mode == "off" else 1), 99, 100 + (0 if mode == "off" else 1), mode)
            strict_runs[mode] = trial
            if receipt["emulator_seen"]:
                receipt["strict"]["status"] = "invalid-emulator"
                receipt["status"] = "invalid-emulator"
                save()
                return 4
        strict_pair = {"status": "excluded", "reason": ""}
        off, on = strict_runs["off"], strict_runs["on"]
        dirty = []
        for arm in (off, on):
            if arm["status"] != "completed":
                dirty.append(f"{arm['name']}: {arm['status']}: {arm.get('error', '')}")
                continue
            for row in arm["host_samples"] + [arm["host_after"]]:
                if not row["clear"]:
                    dirty.append({"trial": arm["name"], "row": row})
        if dirty:
            strict_pair["status"] = "pending-invalid-trial"
            strict_pair["reason"] = dirty
            receipt["strict"]["blocking_scans"].extend(dirty)
        else:
            try:
                runner["verify_pair"](off["sample"], on["sample"])
                strict_pair["status"] = "included"
                strict_pair["delta_on_minus_off"] = deltas(off["sample"], on["sample"])
            except ValueError as error:
                strict_pair["status"] = "pending-invalid-trial"
                strict_pair["reason"] = f"correctness: {error}"
        receipt["strict"]["trials"] = [off, on]
        receipt["strict"]["pair"] = strict_pair
        receipt["strict"]["status"] = "complete" if strict_pair["status"] == "included" else "pending-invalid-trial"
        receipt["status"] = "relative-complete"
        save()
        print(f"Strict pair: {strict_pair['status']}", flush=True)
        return 0
    except Exception as error:
        receipt["status"] = "failed"
        receipt["error"] = str(error)
        save()
        raise
    finally:
        receipt["finished_utc"] = utc()
        save()
        write_markdown_tables(receipt, out / "summary.md")


if __name__ == "__main__":
    raise SystemExit(main())
