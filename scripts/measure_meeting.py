"""Run matched Windows Meeting V2 witnesses against a locally staged bundle."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import runpy
import statistics
import subprocess
import time

import psutil


def decode_statistics(durations):
    ordered = sorted(durations)
    return {
        "decoder_requests": len(ordered),
        "decode_p50_ms": statistics.median(ordered) if ordered else None,
        "decode_p95_ms": ordered[math.ceil(0.95 * len(ordered)) - 1] if ordered else None,
    }


def verify_pair(off, on):
    if (off["labels"], on["labels"]) != ("off", "on"):
        raise ValueError("the two runs did not select opposite speaker modes")
    for key in ("threads", "fixture_frames", "raw_sha256", "request_frames", "request_owned_ranges"):
        if off[key] != on[key]:
            raise ValueError(f"the two runs disagree on {key}")
    for key in ("first_activity_ms", "first_provisional_ms", "first_accepted_label_ms", "stop_to_labels_ms"):
        if off[key] is not None:
            raise ValueError(f"labels-off emitted {key}")
    for key in ("first_activity_ms", "first_provisional_ms"):
        if on[key] is None or on[key] >= on["stop_ms"]:
            raise ValueError(f"labels-on did not emit {key} before Stop")
    accepted = on["first_accepted_label_ms"]
    if accepted is not None and not 0 <= accepted <= on["stop_ms"]:
        raise ValueError("the accepted-word label timestamp is outside capture")
    if on["stop_to_labels_ms"] is None:
        raise ValueError("labels-on did not publish final labels")


def check_host(watch, tracked, host_samples, started):
    found, outside = watch.check(p.pid for p in tracked.values() if p.is_running())
    host_samples.append({"elapsed_s": time.monotonic() - started, "cpu_pct": psutil.cpu_percent(),
                         "outside": outside, "busy": found})
    if found:
        raise RuntimeError(f"host contention during Meeting witness: {found}")


def stop_trial(child, tracked):
    # Refresh the owned tree before terminating it, including children started since the last sample.
    if child.poll() is None:
        try:
            for proc in psutil.Process(child.pid).children(recursive=True):
                tracked[(proc.pid, proc.create_time())] = proc
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            pass
        finally:
            child.kill()
            child.wait()
    descendants = [proc for (pid, _), proc in tracked.items() if pid != child.pid]
    denied = []
    for proc in reversed(descendants):
        try:
            proc.kill()
        except psutil.NoSuchProcess:
            pass
        except psutil.AccessDenied:
            denied.append(proc.pid)
    _, alive = psutil.wait_procs(descendants, timeout=5)
    if alive:
        raise RuntimeError(f"benchmark descendants still alive: {[proc.pid for proc in alive]}; denied: {denied}")


def trial(command, env, logfile, watch, host_samples):
    started = time.monotonic()
    next_scan = started + 1
    with logfile.open("xb") as stream:
        child = subprocess.Popen(command, cwd=Path(command[0]).parent, env=env,
                                 stdout=stream, stderr=subprocess.STDOUT)
        tracked = {}
        cpu = {}
        peak_rss = 0
        try:
            parent = psutil.Process(child.pid)
            while child.poll() is None:
                try:
                    running = [parent, *parent.children(recursive=True)]
                except psutil.NoSuchProcess:
                    if child.poll() is not None:
                        break
                    raise
                rss = 0
                for proc in running:
                    try:
                        with proc.oneshot():
                            key = (proc.pid, proc.create_time())
                            tracked[key] = proc
                            times = proc.cpu_times()
                            cpu[key] = (proc.name(), times.user + times.system)
                            rss += proc.memory_info().rss
                    except psutil.NoSuchProcess:
                        continue
                peak_rss = max(peak_rss, rss)
                now = time.monotonic()
                if now - started >= 180:
                    raise TimeoutError(f"Meeting witness exceeded 180 seconds: {logfile}")
                if watch is not None and now >= next_scan:
                    check_host(watch, tracked, host_samples, started)
                    next_scan = now + 1
                time.sleep(0.025)
            process_wall_ms = (time.monotonic() - started) * 1000
            if watch is not None:
                check_host(watch, tracked, host_samples, started)
            if child.returncode:
                raise RuntimeError(f"Meeting witness exited {child.returncode}: {logfile}")
        except BaseException:
            stop_trial(child, tracked)
            raise
    prefix = "MEETING_BENCH "
    rows = [json.loads(line.split(prefix, 1)[1]) for line in logfile.read_text(encoding="utf-8").splitlines()
            if prefix in line]
    if len(rows) != 1:
        raise ValueError(f"expected exactly one Meeting result: {logfile}")
    row = rows[0]
    if (row["first_plain_ms"] is None or not row["decode_ms"]
            or len(row["decode_ms"]) != len(row["request_frames"])
            or len(row["request_owned_ranges"]) != len(row["request_frames"])):
        raise ValueError(f"missing plain text or resident exchange observations: {logfile}")
    return {
        **row, **decode_statistics(row["decode_ms"]),
        "process_wall_ms": process_wall_ms,
        "cpu_seconds_sampled": sum(seconds for _, seconds in cpu.values()),
        "peak_summed_rss_mib": peak_rss / (1024 * 1024),
        "observed_children": sorted(name for (pid, _), (name, _) in cpu.items() if pid != child.pid),
    }


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("exe", "fixture", "speech-model", "speaker-model", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--smoke", action="store_true", help="one short correctness pair; timings are not performance evidence")
    mode.add_argument("--quiet-watch", type=Path, help="existing Phase 1 runner that provides HostWatch and gate")
    parser.add_argument("--threads", type=int, choices=(2, 4, 6, 8), default=4)
    parser.add_argument("--pairs", type=int, default=1)
    # A package carries one complete engine per CPU tier. Measurements must name
    # the tier they describe: the generic baseline in crispasr/ is deliberately
    # the slowest, and a receipt that does not say which engine ran is misleading.
    parser.add_argument("--engine-tier", choices=("baseline", "avx2", "avx512"), default="baseline",
                        help="engine directory to measure (default: the generic baseline in crispasr/)")
    args = parser.parse_args()
    if args.pairs < 1 or (args.smoke and args.pairs != 1):
        parser.error("use a positive pair count, exactly one for smoke")
    exe, fixture, speech, speakers = (path.resolve(strict=True) for path in
                                     (args.exe, args.fixture, args.speech_model, args.speaker_model))
    bundle = exe.parent / "crispasr"
    if args.engine_tier != "baseline":
        bundle = bundle / args.engine_tier
    command = [str(exe), "--ignored", "--exact", "measure_live_meeting_pair", "--test-threads=1", "--nocapture"]
    hashes = {str(path): sha256(path) for path in (exe, fixture, speech, speakers, *sorted(bundle.iterdir()))
              if path.is_file()}
    if args.quiet_watch:
        args.quiet_watch = args.quiet_watch.resolve(strict=True)
        hashes[str(args.quiet_watch)] = sha256(args.quiet_watch)
        quiet = runpy.run_path(str(args.quiet_watch))
    else:
        quiet = None
    out = args.out.resolve()
    out.mkdir()
    receipt = {
        "status": "incomplete", "smoke": args.smoke,
        "utc": datetime.now(timezone.utc).isoformat(), "host": platform.platform(),
        "cpu": platform.processor(), "logical_cpus": psutil.cpu_count(),
        "ram_bytes": psutil.virtual_memory().total,
        "python": platform.python_version(), "psutil": psutil.__version__,
        "engine_tier": args.engine_tier,
        "sha256": hashes, "command": command, "trials": [], "host_events": [],
    }
    common = {key: value for key, value in os.environ.items()
              if not key.upper().startswith(("UTTERLANE_TEST_", "UTTERLANE_BENCH_"))}
    settings = {
        "UTTERLANE_TEST_CRISPASR": str(bundle / "crispasr.exe"),
        "UTTERLANE_TEST_MULTISPEAKER_WAV": str(fixture), "UTTERLANE_TEST_GGUF": str(speech),
        "UTTERLANE_BENCH_THREADS": str(args.threads),
    }
    if args.smoke:
        settings["UTTERLANE_BENCH_SMOKE"] = "1"
    try:
        for index in range(args.pairs):
            samples = {}
            for label_mode in (("off", "on") if index % 2 == 0 else ("on", "off")):
                name = f"{index + 1:02d}-{label_mode}"
                scratch = out / name
                scratch.mkdir()
                env = dict(settings, TEMP=str(scratch), TMP=str(scratch), TMPDIR=str(scratch),
                           UTTERLANE_BENCH_LABELS=label_mode)
                if label_mode == "on":
                    env["UTTERLANE_TEST_SPEAKER_GGUF"] = str(speakers)
                run = {"name": name, "env": env, "host_samples": [], "status": "incomplete"}
                receipt["trials"].append(run)
                watch = quiet["HostWatch"]() if quiet else None
                if quiet:
                    run["quiet_wait_s"] = quiet["gate"](watch, receipt, name, 12)
                sample = trial(command, dict(common, **env), out / f"{name}.log", watch, run["host_samples"])
                worker_seen = "utterlane-speaker-stream.exe" in sample["observed_children"]
                if worker_seen != (label_mode == "on"):
                    raise ValueError(f"{name}: speaker process did not match selected mode")
                samples[label_mode] = run["sample"] = sample
                run["status"] = "completed"
                print(f"{name}: {sample['decoder_requests']} resident exchanges, PCM and route checks passed",
                      flush=True)
            verify_pair(samples["off"], samples["on"])
        receipt["status"] = "smoke-passed" if args.smoke else "measurement-complete"
    except Exception as error:
        receipt["error"] = str(error)
        raise
    finally:
        (out / "metrics.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
