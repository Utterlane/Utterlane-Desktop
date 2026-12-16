"""Run one strict labels-off/labels-on absolute Meeting V2 pair.

Test-only wrapper around the pinned staged witness and the committed
``scripts/measure_meeting.py``. It does not rebuild or change the product.

The admission gate is 20 consecutive ~15 s scans with no process above 0.65
logical cores and no build/test/Utterlane/emulator instance. The pair is exactly
one labels-off trial followed by one labels-on trial. Any qemu/LDPlayer instance,
named build/test/Utterlane process, or process above 0.65 cores at any point in
the measured window marks the pair invalid. A post-run check repeats the test.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import runpy
import shutil
import sys
import time

import psutil

WRAPPER = Path(__file__).with_name("measure_meeting_interleaved.py")
SPEC = importlib.util.spec_from_file_location("meeting_interleaved", WRAPPER)
MI = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MI)

AUDIO_SECONDS = 70.8
FIXTURE_FRAMES = 1_132_800
GATE_SCANS = 20
GATE_INTERVAL_S = 15.0
GATE_DEADLINE_S = 1800.0
THREADS = 4


def utc() -> str:
    return datetime.now(timezone.utc).isoformat()


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def save_json(path: Path, value) -> None:
    staging = path.with_suffix(path.suffix + ".part")
    staging.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    staging.replace(path)


def append_jsonl(path: Path, value) -> None:
    with path.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(value) + "\n")


def findings_for(rows, where_prefix):
    findings = []
    for where, row in rows:
        if row.get("emulator"):
            findings.append({"where": f"{where_prefix}:{where}", "kind": "emulator",
                             "detail": row["emulator"]})
        if row.get("named"):
            findings.append({"where": f"{where_prefix}:{where}", "kind": "named",
                             "detail": [{"name": item["name"], "pid": item["pid"],
                                         "classification": item.get("classification")}
                                        for item in row["named"]]})
        if row.get("hot"):
            findings.append({"where": f"{where_prefix}:{where}", "kind": "heavy",
                             "detail": [{"name": item["name"], "pid": item["pid"],
                                         "cores": item["cores"], "observed_s": item.get("observed_s")}
                                        for item in row["hot"]]})
    return findings


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    base = Path(os.environ["LOCALAPPDATA"]) / "Temp/opencode"
    models = Path(os.environ["LOCALAPPDATA"]) / "Utterlane Desktop/models"
    parser.add_argument("--exe", type=Path, default=base / "utterlane-meeting-v2-witness-stage-review-20261206/meeting-v2-witness.exe")
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--speech-model", type=Path, default=models / "parakeet-ultra-q8_0.gguf")
    parser.add_argument("--speaker-model", type=Path, default=models / "Nemotron-3-Diarization.q8_0.gguf")
    parser.add_argument("--out", type=Path, default=base / "utterlane-meeting-v2-absolute-20261206")
    parser.add_argument("--gate-deadline", type=float, default=GATE_DEADLINE_S)
    args = parser.parse_args()

    exe = args.exe.resolve(strict=True)
    fixture = args.fixture.resolve(strict=True)
    speech = args.speech_model.resolve(strict=True)
    speaker = args.speaker_model.resolve(strict=True)
    runner_path = Path(__file__).with_name("measure_meeting.py").resolve(strict=True)
    watcher_path = base / "phase1-long-run.py"
    runner = runpy.run_path(str(runner_path))
    watcher = runpy.run_path(str(watcher_path))
    out = args.out.resolve()
    out.mkdir()

    command = [str(exe), "--ignored", "--exact", "measure_live_meeting_pair",
               "--test-threads=1", "--nocapture"]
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
    for name, expected in MI.BUNDLE_PINS.items():
        path = bundle / name
        observed = sha256(path)
        bundle_hashes[str(path)] = observed
        if observed != expected:
            raise RuntimeError(f"Bundle pin differs for {path}: {observed}")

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
        "wrapper_command": [sys.executable, "-B", str(Path(__file__).resolve(strict=True))],
        "sha256": {str(path): sha256(path) for path in [*pins, Path(__file__).resolve(strict=True)]},
        "bundle_sha256": bundle_hashes,
        "gate": {"scans": [], "blocking_scans": [], "admission": None,
                 "interval_s": GATE_INTERVAL_S, "required_scans": GATE_SCANS,
                 "deadline_s": args.gate_deadline},
        "host_check_before": None,
        "trials": [],
        "pair": None,
        "host_check_after": None,
        "invalid_findings": [],
    }
    save = lambda: save_json(out / "metrics.json", receipt)
    save()
    sampler = MI.HostSampler(watcher)

    def record_findings(findings):
        if findings:
            receipt["invalid_findings"].extend(findings)
            save()
            return True
        return False

    def gate():
        started = time.monotonic()
        streak = 0
        scans = receipt["gate"]["scans"]
        while True:
            scan = sampler.cpu_scan(GATE_INTERVAL_S, exclude_benchmark=False)
            scan["scan"] = len(scans) + 1
            scan["consecutive_clear"] = streak + 1 if scan["clear"] else 0
            scans.append(scan)
            streak = scan["consecutive_clear"]
            append_jsonl(out / "gate-scans.jsonl", scan)
            print(json.dumps({k: scan[k] for k in ("scan", "elapsed_s", "window_s", "cpu_pct",
                                                   "clear", "consecutive_clear")})
                  + (f" hot={scan['hot']}" if scan["hot"] else "")
                  + (f" named={scan['named']}" if scan["named"] else "")
                  + (f" emulator={scan['emulator']}" if scan["emulator"] else ""), flush=True)
            if scan["emulator"]:
                receipt["status"] = "invalid-emulator"
                receipt["invalid_findings"].append(
                    {"where": f"gate:scan-{scan['scan']}", "kind": "emulator",
                     "detail": scan["emulator"]})
                save()
                return False
            if not scan["clear"]:
                receipt["gate"]["blocking_scans"].append(scan)
            if streak >= GATE_SCANS:
                receipt["gate"]["admission"] = scan
                save()
                return True
            if time.monotonic() - started >= args.gate_deadline:
                receipt["status"] = "blocked-admission"
                save()
                return False

    def trial(name, mode):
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
        row = {
            "name": name, "arm": mode,
            "host_before": sampler.check(2.0, exclude_benchmark=True),
            "host_samples": [], "status": "started",
        }
        receipt["trials"].append(row)
        save()
        monitor = MI.TrialMonitor(sampler, cpu_interval_s=5.0)
        monitor.start()
        started_epoch = time.time()
        try:
            sample = runner["trial"](command, dict(common, **env), out / f"{name}.log", None, [])
            if ("utterlane-speaker-stream.exe" in sample["observed_children"]) != (mode == "on"):
                raise ValueError(f"{name}: speaker process did not match selected mode")
            if (sample["labels"], sample["threads"], sample["fixture_frames"]) != (mode, THREADS, FIXTURE_FRAMES):
                raise ValueError(f"{name}: wrong mode, thread count or fixture frame count")
            row["sample"] = sample
            row["status"] = "completed"
        except Exception as error:
            row["status"] = "excluded"
            row["error"] = str(error)
        finally:
            monitor.stop()
            row["host_samples"] = monitor.rows
            row["host_after"] = sampler.check(2.0, exclude_benchmark=True)
        killed, lingering = MI.terminate_lingering(started_epoch)
        if killed or lingering:
            row["status"] = "excluded"
            row["error"] = f"lingering benchmark processes: killed={killed} remaining={lingering}"
        save()
        print(f"{name}: {row['status']}" + (f" ({row.get('error')})" if row.get("error") else ""),
              flush=True)
        return row

    try:
        print(f"Starting strict {GATE_SCANS} x {GATE_INTERVAL_S:g} s admission gate", flush=True)
        if not gate():
            save()
            return 3
        pre = sampler.check(2.0, exclude_benchmark=False)
        receipt["host_check_before"] = pre
        save()
        if not pre["clear"]:
            receipt["status"] = "blocked-pre-run"
            receipt["invalid_findings"].append(
                {"where": "pre-run", "kind": "not-clear", "detail": pre})
            save()
            return 3
        print(f"Admitted on gate scan {receipt['gate']['admission']['scan']}", flush=True)

        off = trial("absolute-off", "off")
        on = trial("absolute-on", "on")
        post = sampler.check(3.0, exclude_benchmark=False)
        receipt["host_check_after"] = post
        save()

        findings = []
        for row in (off, on):
            findings.extend(findings_for(
                [("before", row["host_before"]),
                 *[("during", item) for item in row["host_samples"]],
                 ("after", row["host_after"])],
                row["name"]))
        findings.extend(findings_for([("pre-run", pre), ("post-run", post)], "run"))
        record_findings(findings)

        pair = {"status": "invalid", "findings": findings, "delta_on_minus_off": None}
        if off["status"] != "completed" or on["status"] != "completed":
            pair["reason"] = "; ".join(
                f"{row['name']}: {row['status']}: {row.get('error', '')}"
                for row in (off, on) if row["status"] != "completed")
        elif findings:
            pair["reason"] = "host contention or emulator finding in the measured window"
        else:
            try:
                runner["verify_pair"](off["sample"], on["sample"])
                pair["status"] = "valid"
                pair["delta_on_minus_off"] = MI.deltas(off["sample"], on["sample"])
                pair["reason"] = ""
            except ValueError as error:
                pair["status"] = "invalid"
                pair["reason"] = f"correctness: {error}"
        pair["rtf"] = {}
        for row in (off, on):
            if row["status"] == "completed":
                wall_s = row["sample"]["wall_ms"] / 1000.0
                pair["rtf"][row["arm"]] = {
                    "wall_s": wall_s,
                    "audio_per_wall": AUDIO_SECONDS / wall_s,
                }
        receipt["pair"] = pair
        receipt["status"] = "valid-pair" if pair["status"] == "valid" else "invalid-pair"
        save()
        print(f"Absolute pair: {pair['status']} {pair.get('reason', '')}", flush=True)
        return 0 if pair["status"] == "valid" else 4
    except Exception as error:
        receipt["status"] = "failed"
        receipt["error"] = str(error)
        save()
        raise
    finally:
        receipt["finished_utc"] = utc()
        save()


if __name__ == "__main__":
    raise SystemExit(main())
