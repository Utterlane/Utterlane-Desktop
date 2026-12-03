"""Independent checks for the HUD parity fixtures.

Run from any directory:
    python -B tests/hud_parity_fixture.py
    python -B tests/hud_parity_fixture.py --json
    python -B tests/hud_parity_fixture.py --trace PATH/TO/hud.jsonl

This script deliberately does not import the product's waveform code. It recomputes the
documented 25 ms / 40 samples-per-second / six-sample-reserve contract so a renderer and
its oracle cannot share the same mistake. Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
QA = ROOT / "docs" / "qa" / "hud-parity"
METER = QA / "fixtures" / "synthetic-meter-v1.json"
METER_HASH = QA / "fixtures" / "synthetic-meter-v1.sha256"
SCENARIO = QA / "fixtures" / "hud-motion-v1.json"

SCALE_PRESETS = (50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250, 300)
STATES = {"idle", "recording", "stop_tail", "finishing", "result"}
REVEALS = {"collapsed", "expanded"}


class CheckError(RuntimeError):
    """A fixture or trace contradicts the documented QA contract."""


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def load(path: Path) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise CheckError(f"cannot read {path}: {exc}") from exc


def check(condition: bool, message: str) -> None:
    if not condition:
        raise CheckError(message)


def expected_point(meter: dict, at_ms: int) -> float:
    """Painted sample position at a timestamp, from the documented clock contract."""
    schedule = meter["schedule"]
    initial = schedule["initial_newest"]
    batch = schedule["batch_samples"]
    period = schedule["batch_period_ms"]
    count = schedule["batch_count"]
    reserve = meter["reserve_samples"]
    sample_ms = meter["sample_period_ms"]
    newest = initial + batch * min(at_ms // period, count)
    return min(initial - reserve + at_ms / sample_ms, float(newest))


def check_meter(meter_path: Path, hash_path: Path) -> dict:
    meter = load(meter_path)
    check(meter.get("schema") == "utterlane.hud-meter/1", "meter schema must be utterlane.hud-meter/1")
    check(meter.get("id") == "synthetic-meter-v1", "meter id must be synthetic-meter-v1")
    check(meter.get("sample_period_ms") == 25, "meter sample period must be 25 ms")
    check(meter.get("reserve_samples") == 6, "meter reserve must be six samples")
    check(meter.get("visible_samples") == 58, "meter must expose 58 visible samples")
    check(meter.get("frame_period_us") == 16667, "meter frame grid must be 16667 us")
    levels = meter.get("levels")
    check(isinstance(levels, list) and len(levels) == 480, "meter needs 480 levels")
    check(all(isinstance(level, int) and 0 <= level <= 100 for level in levels), "levels must be integers 0..100")
    check(len(set(levels)) >= 32, "meter needs at least 32 distinct levels to exercise interpolation")
    check(any(levels[i] != levels[i + 1] for i in range(len(levels) - 1)), "meter must not be flat")
    check(
        not any(len(set(levels[i : i + 64])) == 1 for i in range(len(levels) - 63)),
        "meter must not contain a full flat 64-level window",
    )
    schedule = meter["schedule"]
    check(schedule["initial_newest"] == 8, "meter must start at newest sequence 8")
    check(schedule["batch_samples"] == 4, "meter must publish four samples per batch")
    check(schedule["batch_period_ms"] == 100, "meter batches must be 100 ms apart")
    check(schedule["batch_count"] == 100, "meter must provide ten seconds of batches")
    last_newest = schedule["initial_newest"] + schedule["batch_samples"] * schedule["batch_count"]
    check(last_newest < len(levels), "meter history must cover the last scheduled batch")

    for checkpoint in meter.get("checkpoints", []):
        expected = expected_point(meter, checkpoint["at_ms"])
        check(
            abs(checkpoint["point"] - expected) < 1e-6,
            f"checkpoint {checkpoint['at_ms']} ms says {checkpoint['point']}, oracle says {expected}",
        )
        newest = schedule["initial_newest"] + schedule["batch_samples"] * min(
            checkpoint["at_ms"] // schedule["batch_period_ms"], schedule["batch_count"]
        )
        check(checkpoint["newest"] == newest, f"checkpoint {checkpoint['at_ms']} ms newest mismatch")
        check(
            checkpoint["moving"] == (expected < newest),
            f"checkpoint {checkpoint['at_ms']} ms moving flag mismatch",
        )

    recorded = hash_path.read_text(encoding="utf-8").split()[0].lower()
    actual = sha256(meter_path)
    check(recorded == actual, f"meter hash {actual} does not match recorded {recorded}")
    check(
        meter["invariants"]["level_count"] == len(levels)
        and meter["invariants"]["level_min"] == min(levels)
        and meter["invariants"]["level_max"] == max(levels)
        and meter["invariants"]["distinct_levels"] == len(set(levels)),
        "meter invariant summary is stale",
    )
    return meter


def check_scenario(scenario_path: Path, meter: dict, meter_hash: str) -> dict:
    scenario = load(scenario_path)
    check(scenario.get("schema") == "utterlane.hud-qa/1", "scenario schema must be utterlane.hud-qa/1")
    check(scenario.get("id") == "hud-motion-v1", "scenario id must be hud-motion-v1")
    check(scenario.get("requires_feature") == "qa-hud", "scenario must require the qa-hud feature")
    check(scenario.get("release_forbidden") is True, "scenario must be forbidden in release builds")
    check(set(scenario.get("themes", [])) == {"light", "dark"}, "scenario must cover both themes")
    check(scenario["meter"]["id"] == meter["id"], "scenario meter id is stale")
    check(scenario["meter"]["sha256"] == meter_hash, "scenario meter hash is stale")
    check(scenario["meter"]["path"] == "synthetic-meter-v1.json", "scenario meter path is stale")

    timeline = scenario.get("timeline")
    check(isinstance(timeline, list) and len(timeline) >= 8, "scenario needs the full state timeline")
    previous = -1
    for event in timeline:
        at = event.get("at_ms")
        check(isinstance(at, int) and at >= 0, "timeline timestamps must be non-negative integers")
        check(at > previous, "timeline must be strictly ordered")
        previous = at
        check(event.get("state") in STATES, f"unknown state {event.get('state')!r}")
        check(event.get("reveal") in REVEALS, f"unknown reveal {event.get('reveal')!r}")
        if "progress" in event:
            progress = event["progress"]
            check(progress is None or 0 <= progress <= 1, "progress must be null or 0..1")
        if "caption" in event:
            check(event["caption"] == scenario["caption_text"], "scenario caption must use the synthetic text")

    actions = scenario.get("actions", [])
    for action in actions:
        check(isinstance(action.get("at_ms"), int), "action needs at_ms")
        if action["name"] == "scale":
            check(action["from_percent"] in SCALE_PRESETS, "scale start must be an approved preset")
            check(action["to_percent"] in SCALE_PRESETS, "scale end must be an approved preset")
    return scenario


def check_trace(trace_path: Path) -> dict:
    records = []
    for number, line in enumerate(trace_path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip():
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError as exc:
            raise CheckError(f"trace line {number} is not JSON: {exc}") from exc
        check(record.get("schema") == "utterlane.hud-trace/1", f"trace line {number}: wrong schema")
        check(record.get("foreground") is not None, f"trace line {number}: no foreground witness")
        window = record.get("window", {})
        check(all(key in window for key in ("x", "y", "w", "h", "dpi")), f"trace line {number}: incomplete window")
        check(window["dpi"] > 0, f"trace line {number}: dpi must be positive")
        records.append(record)
    check(len(records) >= 2, "trace needs at least two frames")
    for before, after in zip(records, records[1:]):
        check(after["ts_us"] >= before["ts_us"], "trace timestamps must not go backwards")
    return {"records": len(records), "first_us": records[0]["ts_us"], "last_us": records[-1]["ts_us"]}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="print a manifest fragment")
    parser.add_argument("--trace", type=Path, help="validate a HUD JSONL trace instead of only fixtures")
    args = parser.parse_args()
    try:
        meter = check_meter(METER, METER_HASH)
        scenario = check_scenario(SCENARIO, meter, sha256(METER))
        result = {
            "meter": {
                "path": METER.relative_to(ROOT).as_posix(),
                "sha256": sha256(METER),
                "levels": len(meter["levels"]),
                "checkpoints": meter["checkpoints"],
            },
            "scenario": {
                "path": SCENARIO.relative_to(ROOT).as_posix(),
                "sha256": sha256(SCENARIO),
                "states": len(scenario["timeline"]),
                "actions": len(scenario.get("actions", [])),
            },
        }
        if args.trace:
            result["trace"] = check_trace(args.trace.resolve(strict=True))
        if args.json:
            print(json.dumps(result, indent=2))
        else:
            print(f"PASS meter {result['meter']['sha256']} ({result['meter']['levels']} levels)")
            print(f"PASS scenario {result['scenario']['sha256']} ({result['scenario']['states']} states)")
            if args.trace:
                print(f"PASS trace {result['trace']}")
        return 0
    except (CheckError, OSError) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
