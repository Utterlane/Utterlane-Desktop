"""Compare Q5_K with Q8_0 at word level on the pinned 70.8 s fixture.

The existing Meeting witness is used only as a measurement instrument with the
fixed full-rate speaker schedule, final labels off and identity mismatches
allowed. The comparison aligns a global speaker-channel permutation before
counting errors, because a quantization change may relabel the same voices
without changing who spoke.
"""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import runpy
import statistics
import time

import psutil


AUDIO_SECONDS = 70.8
LOCALAPPDATA = Path(os.environ["LOCALAPPDATA"])
ROOT = Path(os.environ.get("UTTERLANE_Q5K_ROOT", LOCALAPPDATA / "Temp/opencode/utterlane-q5k-20261206"))
STAGE = Path(os.environ.get("UTTERLANE_SPEAKER_STAGE", LOCALAPPDATA / "Temp/opencode/utterlane-speaker-schedule-stage-20261206"))
EXE = Path(os.environ.get("UTTERLANE_SPEAKER_WITNESS", STAGE / "meeting-speaker-schedule.exe"))
FIXTURE = Path(os.environ.get("UTTERLANE_TEST_MULTISPEAKER_WAV", "C:/git/crispasr/samples/multispeaker.wav"))
SPEECH = Path(os.environ.get("UTTERLANE_TEST_GGUF", LOCALAPPDATA / "Utterlane Desktop/models/parakeet-ultra-q8_0.gguf"))
Q8 = Path(os.environ.get("UTTERLANE_Q8_SPEAKER_GGUF", LOCALAPPDATA / "Utterlane Desktop/models/Nemotron-3-Diarization.q8_0.gguf"))
Q5 = Path(os.environ.get("UTTERLANE_Q5_SPEAKER_GGUF", ROOT / "Nemotron-3-Diarization.q5_k.gguf"))
RUNNER = Path(__file__).with_name("measure_meeting.py")


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def runs(indices):
    if not indices:
        return []
    result = []
    start = previous = indices[0]
    for value in indices[1:]:
        if value == previous + 1:
            previous = value
        else:
            result.append((start, previous))
            start = previous = value
    result.append((start, previous))
    return result


def label_transitions(labels):
    transitions = []
    previous = object()
    for span in labels:
        speaker = span["speaker"]
        if speaker != previous:
            transitions.append((int(span["start_ms"]), speaker))
            previous = speaker
    return transitions


def boundary_offsets(reference_labels, candidate_labels):
    reference = label_transitions(reference_labels)
    candidate = label_transitions(candidate_labels)
    offsets = []
    for time_ms, speaker in reference:
        matching = [other for other, other_speaker in candidate if other_speaker == speaker]
        if matching:
            offsets.append(abs(min(matching, key=lambda other: abs(other - time_ms)) - time_ms))
    offsets.sort()
    median = statistics.median(offsets) if offsets else None
    p95 = offsets[min(len(offsets) - 1, int(0.95 * len(offsets) + 0.999999) - 1)] if offsets else None
    return median, p95, len(offsets)


def channel_map(reference_evidence, candidate_evidence):
    """Map the candidate's voice channels onto the reference's channels."""
    reference = (reference_evidence or {}).get("mapping") or []
    candidate = (candidate_evidence or {}).get("mapping") or []
    result = {}
    for voice in range(min(2, len(reference), len(candidate))):
        if reference[voice] and candidate[voice]:
            result[candidate[voice]] = reference[voice]
    return result


def map_words(words, mapping):
    return [None if speaker is None else mapping.get(speaker, speaker) for speaker in words]


def map_labels(labels, mapping):
    return [{**span, "speaker": None if span["speaker"] is None else mapping.get(span["speaker"], span["speaker"])}
            for span in labels]


def compare(reference_words, candidate_words, reference_labels, candidate_labels):
    count = min(len(reference_words), len(candidate_words))
    different = []
    unlabeled = []
    same = 0
    for index in range(count):
        expected = reference_words[index]
        observed = candidate_words[index]
        if expected is None:
            continue
        if observed is None:
            unlabeled.append(index)
        elif observed == expected:
            same += 1
        else:
            different.append(index)
    denominator = same + len(different) + len(unlabeled)
    median, p95, transitions = boundary_offsets(reference_labels, candidate_labels)
    return {
        "words": count,
        "reference_labeled_words": denominator,
        "same_speaker_words": same,
        "identity_agreement_percent": round(100.0 * same / denominator, 3) if denominator else None,
        "different_speaker_words": len(different),
        "different_speaker_segments": len(runs(different)),
        "unlabeled_words": len(unlabeled),
        "unlabeled_segments": len(runs(unlabeled)),
        "boundary_median_ms": None if median is None else round(median, 3),
        "boundary_p95_ms": None if p95 is None else round(p95, 3),
        "boundary_transitions": transitions,
    }


def trial(name, model, runner, common):
    scratch = OUT / name
    scratch.mkdir()
    env = dict(common, **{
        "TEMP": str(scratch), "TMP": str(scratch), "TMPDIR": str(scratch),
        "UTTERLANE_BENCH_LABELS": "on", "UTTERLANE_BENCH_THREADS": "4",
        "UTTERLANE_BENCH_SPEAKER_MODE": "fixed",
        "UTTERLANE_BENCH_SPEAKER_WINDOW_MS": "20",
        "UTTERLANE_BENCH_FINAL_LABELS": "off",
        "UTTERLANE_BENCH_ALLOW_IDENTITY_MISMATCH": "1",
        "UTTERLANE_TEST_CRISPASR": str(STAGE / "crispasr/crispasr.exe"),
        "UTTERLANE_TEST_MULTISPEAKER_WAV": str(FIXTURE),
        "UTTERLANE_TEST_GGUF": str(SPEECH),
        "UTTERLANE_TEST_SPEAKER_GGUF": str(model),
    })
    started = time.monotonic()
    sample = runner["trial"](COMMAND, env, OUT / f"{name}.log", None, [])
    sample["trial_wall_s"] = time.monotonic() - started
    print(f"{name}: wall {sample['wall_ms']/1000:.3f}s cpu {sample['cpu_seconds_sampled']:.3f}s "
          f"rss {sample['peak_summed_rss_mib']:.1f} MiB words {len(sample['speaker_word_ids'])}", flush=True)
    return sample


def main() -> int:
    global OUT, COMMAND
    exe = EXE.resolve(strict=True)
    fixture = FIXTURE.resolve(strict=True)
    speech = SPEECH.resolve(strict=True)
    q8 = Q8.resolve(strict=True)
    q5 = Q5.resolve(strict=True)
    runner = runpy.run_path(str(RUNNER.resolve(strict=True)))
    assert sha256(fixture) == "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c"
    assert sha256(q8) == "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1"
    assert sha256(q5) == "28ab2ef94b80c694099952a7eed70a21682f5362c4399d97886b2d8d5e4235aa"
    OUT = ROOT / "witness-r1"
    OUT.mkdir()
    COMMAND = [str(exe), "--ignored", "--exact", "measure_live_meeting_pair",
               "--test-threads=1", "--nocapture"]
    common = {key: value for key, value in os.environ.items()
              if not key.upper().startswith(("UTTERLANE_TEST_", "UTTERLANE_BENCH_"))}
    pairs = []
    for pair_index in range(2):
        order = (("q8", q8), ("q5", q5)) if pair_index == 0 else (("q5", q5), ("q8", q8))
        samples = {}
        for name, model in order:
            samples[name] = trial(f"pair{pair_index + 1}-{name}", model, runner, common)
        reference = samples["q8"]
        candidate = samples["q5"]
        mapping = channel_map(reference["speaker_voice_evidence"], candidate["speaker_voice_evidence"])
        mapped_words = map_words(candidate["speaker_word_ids"], mapping)
        mapped_labels = map_labels(candidate["speaker_labels"], mapping)
        metrics = compare(reference["speaker_word_ids"], mapped_words,
                          reference["speaker_labels"], mapped_labels)
        raw = compare(reference["speaker_word_ids"], candidate["speaker_word_ids"],
                      reference["speaker_labels"], candidate["speaker_labels"])
        pairs.append({
            "pair": pair_index + 1,
            "q8": {key: reference[key] for key in (
                "wall_ms", "cpu_seconds_sampled", "peak_summed_rss_mib", "decoder_requests",
                "speaker_word_ids", "speaker_labels", "speaker_voice_evidence")},
            "q5": {key: candidate[key] for key in (
                "wall_ms", "cpu_seconds_sampled", "peak_summed_rss_mib", "decoder_requests",
                "speaker_word_ids", "speaker_labels", "speaker_voice_evidence")},
            "mapping": mapping,
            "aligned": metrics,
            "raw": raw,
        })
        print(json.dumps({"pair": pair_index + 1, "mapping": mapping, "aligned": metrics,
                          "raw_different": raw["different_speaker_words"]}, indent=2), flush=True)
        if metrics["different_speaker_words"] > 0:
            print("stopping after the first pair with a different-speaker word", flush=True)
            break
    worker = json.loads((ROOT / "worker" / "metrics.json").read_text(encoding="utf-8"))
    q8_cpu = statistics.median(p["q8"]["cpu_seconds_sampled"] / AUDIO_SECONDS for p in pairs)
    q5_cpu = statistics.median(p["q5"]["cpu_seconds_sampled"] / AUDIO_SECONDS for p in pairs)
    q8_wall = statistics.median(p["q8"]["wall_ms"] for p in pairs)
    q5_wall = statistics.median(p["q5"]["wall_ms"] for p in pairs)
    q8_rss = statistics.median(p["q8"]["peak_summed_rss_mib"] for p in pairs)
    q5_rss = statistics.median(p["q5"]["peak_summed_rss_mib"] for p in pairs)
    result = {
        "source": {"exe": str(exe), "exe_sha256": sha256(exe), "q8": str(q8), "q8_sha256": sha256(q8),
                   "q5": str(q5), "q5_sha256": sha256(q5), "fixture": str(fixture),
                   "fixture_sha256": sha256(fixture), "audio_seconds": AUDIO_SECONDS},
        "pairs": pairs,
        "witness_summary": {
            "q8_cpu_per_audio_s": q8_cpu, "q5_cpu_per_audio_s": q5_cpu,
            "cpu_saved_percent": 100.0 * (q8_cpu - q5_cpu) / q8_cpu,
            "q8_wall_s": q8_wall / 1000.0, "q5_wall_s": q5_wall / 1000.0,
            "wall_saved_percent": 100.0 * (q8_wall - q5_wall) / q8_wall,
            "q8_rss_mib": q8_rss, "q5_rss_mib": q5_rss,
            "rss_saved_percent": 100.0 * (q8_rss - q5_rss) / q8_rss,
        },
        "worker_summary": worker["summary"],
        "worker_cpu_saved_percent": worker["cpu_saved_percent"],
        "worker_wall_saved_percent": worker["wall_saved_percent"],
        "worker_rss_saved_percent": worker["rss_saved_percent"],
    }
    identity_ok = all(p["aligned"]["different_speaker_words"] == 0 and p["aligned"]["unlabeled_words"] == 0
                      for p in pairs)
    cpu_ok = worker["cpu_saved_percent"] >= 15.0
    result["gate"] = {
        "identity_ok": identity_ok,
        "cpu_meaningfully_lower": cpu_ok,
        "thresholds": {"worker_cpu_saved_percent_min": 15.0},
        "passed": identity_ok and cpu_ok,
    }
    (OUT / "metrics.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"gate": result["gate"], "witness_summary": result["witness_summary"],
                      "worker_cpu_saved_percent": result["worker_cpu_saved_percent"]}, indent=2), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
