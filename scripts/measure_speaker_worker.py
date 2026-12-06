"""Measure the incremental speaker worker alone on the pinned fixture.

The app's speaker stage is the native CrispASR worker. This isolates model
startup, inference, CPU and RSS from ASR, while the separate witness measures
word-level identity. The batch size and 12 s input blocks match the product
worker's normal buffered path.
"""

from __future__ import annotations

import array
import hashlib
import json
import os
from pathlib import Path
import statistics
import struct
import subprocess
import threading
import time
import wave

import psutil


AUDIO_SECONDS = 70.8
LOCALAPPDATA = Path(os.environ["LOCALAPPDATA"])
ROOT = Path(os.environ.get("UTTERLANE_Q5K_ROOT", LOCALAPPDATA / "Temp/opencode/utterlane-q5k-20261206"))
STAGE = Path(os.environ.get("UTTERLANE_SPEAKER_STAGE", LOCALAPPDATA / "Temp/opencode/utterlane-speaker-schedule-stage-20261206"))
WORKER = Path(os.environ.get("UTTERLANE_SPEAKER_WORKER", STAGE / "crispasr/utterlane-speaker-stream.exe"))
FIXTURE = Path(os.environ.get("UTTERLANE_TEST_MULTISPEAKER_WAV", "C:/git/crispasr/samples/multispeaker.wav"))
Q8 = Path(os.environ.get("UTTERLANE_Q8_SPEAKER_GGUF", LOCALAPPDATA / "Utterlane Desktop/models/Nemotron-3-Diarization.q8_0.gguf"))
Q5 = Path(os.environ.get("UTTERLANE_Q5_SPEAKER_GGUF", ROOT / "Nemotron-3-Diarization.q5_k.gguf"))


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_exact(stream, size: int) -> bytes:
    data = stream.read(size)
    if len(data) != size:
        raise AssertionError(f"short worker response: {len(data)} of {size} bytes")
    return data


def run(model: Path, pcm: bytes, batch: int = 16, block_frames: int = 192_000) -> dict:
    started = time.perf_counter()
    process = subprocess.Popen(
        [str(WORKER), str(model), str(batch)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    child = psutil.Process(process.pid)
    cpu_start = sum(child.cpu_times()[:2])
    peak_rss = 0
    peak_cpu = cpu_start
    stop_sampling = threading.Event()
    def sample() -> None:
        nonlocal peak_rss, peak_cpu
        while not stop_sampling.is_set():
            try:
                with child.oneshot():
                    peak_cpu = max(peak_cpu, sum(child.cpu_times()[:2]))
                    peak_rss = max(peak_rss, child.memory_info().rss)
            except psutil.NoSuchProcess:
                return
            time.sleep(0.025)
    sampler = threading.Thread(target=sample, name="speaker-cpu-sampler", daemon=True)
    sampler.start()
    rows = 0
    forwards = 0
    try:
        assert read_exact(process.stdout, 8) == b"ULSP\x01\x00\x00\x00"
        blocks = range(0, len(pcm), block_frames * 2)
        for offset in (*blocks, len(pcm)):
            chunk = pcm[offset:offset + block_frames * 2]
            process.stdin.write(struct.pack("<I", len(chunk) // 2) + chunk)
            process.stdin.flush()
            status, count, work = struct.unpack("<III", read_exact(process.stdout, 12))
            assert status == 0
            assert count <= 1400
            rows += count
            forwards += work
            read_exact(process.stdout, count * 8 * 4)
        process.stdin.close()
        assert process.wait(timeout=10) == 0
    finally:
        stop_sampling.set()
        sampler.join(timeout=2)
        if process.poll() is None:
            process.kill()
            process.wait()
    wall = time.perf_counter() - started
    return {
        "model": str(model),
        "sha256": sha256(model),
        "bytes": model.stat().st_size,
        "rows": rows,
        "forwards": forwards,
        "wall_s": wall,
        "cpu_s": peak_cpu - cpu_start,
        "cpu_per_audio_s": (peak_cpu - cpu_start) / AUDIO_SECONDS,
        "rss_mib": peak_rss / (1024 * 1024),
        "audio_per_wall": AUDIO_SECONDS / wall,
    }


def main() -> int:
    assert sha256(FIXTURE) == "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c"
    with wave.open(str(FIXTURE), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (16_000, 1, 2)
        source = array.array("h")
        source.frombytes(wav.readframes(wav.getnframes()))
    # The witness repeats two disjoint voice excerpts and quiet boundaries six
    # times, which is the pinned 70.8 s speaker fixture.
    pcm_samples = array.array("h")
    pcm_samples.extend(source[260_000:332_000])
    pcm_samples.extend([0] * 27_200)
    pcm_samples.extend(source[440_000:])
    pcm_samples.extend([0] * 25_600)
    pcm_samples *= 6
    pcm = pcm_samples.tobytes()
    assert abs(len(pcm) / 2 / 16_000 - AUDIO_SECONDS) < 0.01
    out = ROOT / "worker"
    out.mkdir(exist_ok=True)
    rows = {"q8": [], "q5": []}
    for index in range(3):
        order = (("q8", Q8), ("q5", Q5)) if index % 2 == 0 else (("q5", Q5), ("q8", Q8))
        for name, model in order:
            sample = run(model, pcm)
            sample["repeat"] = index + 1
            rows[name].append(sample)
            print(f"{name} repeat {index + 1}: wall {sample['wall_s']:.3f}s "
                  f"cpu {sample['cpu_s']:.3f}s rss {sample['rss_mib']:.1f} MiB "
                  f"rows {sample['rows']} forwards {sample['forwards']}", flush=True)
    summary = {}
    for name, samples in rows.items():
        summary[name] = {
            "wall_s_median": statistics.median(s["wall_s"] for s in samples),
            "cpu_s_median": statistics.median(s["cpu_s"] for s in samples),
            "cpu_per_audio_s_median": statistics.median(s["cpu_per_audio_s"] for s in samples),
            "rss_mib_median": statistics.median(s["rss_mib"] for s in samples),
            "rows": samples[0]["rows"],
            "forwards": samples[0]["forwards"],
            "samples": samples,
        }
    q8, q5 = summary["q8"], summary["q5"]
    result = {
        "fixture": str(FIXTURE),
        "fixture_sha256": sha256(FIXTURE),
        "audio_seconds": AUDIO_SECONDS,
        "worker": str(WORKER),
        "worker_sha256": sha256(WORKER),
        "summary": summary,
        "wall_saved_percent": 100.0 * (q8["wall_s_median"] - q5["wall_s_median"]) / q8["wall_s_median"],
        "cpu_saved_percent": 100.0 * (q8["cpu_per_audio_s_median"] - q5["cpu_per_audio_s_median"]) / q8["cpu_per_audio_s_median"],
        "rss_saved_percent": 100.0 * (q8["rss_mib_median"] - q5["rss_mib_median"]) / q8["rss_mib_median"],
    }
    (out / "metrics.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result, indent=2), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
