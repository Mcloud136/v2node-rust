#!/usr/bin/env python3
"""Report capability-token adoption from fixed-label journal snapshots."""

import argparse
import json
import re
import subprocess
import sys
from datetime import datetime
from pathlib import Path

SNAPSHOT_RE = re.compile(r"capability metrics.*CapabilityMetricsSnapshot \{(?P<body>.*)\}")
TIMESTAMP_RE = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z")
MODE_RE = re.compile(r"\bmode=(\w+)")
COUNTERS = (
    "requests_total",
    "token_present_total",
    "token_valid_total",
    "accepted_total",
    "rejected_total",
)


def parse_snapshots(text: str) -> list[dict]:
    snapshots = []
    for line in text.splitlines():
        match = SNAPSHOT_RE.search(line)
        timestamp = TIMESTAMP_RE.search(line)
        mode = MODE_RE.search(line)
        if match is None or timestamp is None or mode is None:
            continue
        values = {
            name: int(value)
            for name, value in re.findall(r"(\w+): (\d+)", match.group("body"))
        }
        if not all(name in values for name in COUNTERS):
            continue
        snapshots.append(
            {"timestamp": timestamp.group(0), "mode": mode.group(1), **values}
        )
    return snapshots


def latest_segment(snapshots: list[dict]) -> list[dict]:
    if not snapshots:
        return []
    start = 0
    for index in range(1, len(snapshots)):
        if snapshots[index]["requests_total"] < snapshots[index - 1]["requests_total"]:
            start = index
    return snapshots[start:]


def build_report(
    snapshots: list[dict],
    min_ratio: float,
    min_samples: int,
    min_span_hours: float,
    required_mode: str | None,
) -> dict:
    segment = latest_segment(snapshots)
    if len(segment) < 2:
        return {
            "ok": False,
            "reason": "insufficient_samples",
            "samples": len(segment),
            "min_samples": min_samples,
        }
    first, last = segment[0], segment[-1]
    deltas = {name: last[name] - first[name] for name in COUNTERS}
    requests = deltas["requests_total"]
    valid_ratio = deltas["token_valid_total"] / requests if requests else 0.0
    reject_ratio = deltas["rejected_total"] / requests if requests else 0.0
    first_time = datetime.fromisoformat(first["timestamp"].replace("Z", "+00:00"))
    last_time = datetime.fromisoformat(last["timestamp"].replace("Z", "+00:00"))
    span_hours = (last_time - first_time).total_seconds() / 3600.0
    modes = sorted({sample["mode"] for sample in segment})
    mode_ok = required_mode is None or modes == [required_mode]
    ok = (
        len(segment) >= min_samples
        and span_hours >= min_span_hours
        and valid_ratio >= min_ratio
        and mode_ok
    )
    return {
        "ok": ok,
        "reason": "ok" if ok else "gate_not_met",
        "first_timestamp": first["timestamp"],
        "last_timestamp": last["timestamp"],
        "span_hours": span_hours,
        "samples": len(segment),
        "min_samples": min_samples,
        "min_span_hours": min_span_hours,
        "min_ratio": min_ratio,
        "required_mode": required_mode,
        "modes": modes,
        "deltas": deltas,
        "token_valid_ratio": valid_ratio,
        "reject_ratio": reject_ratio,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("journal_file", nargs="?", type=Path)
    parser.add_argument("--unit", default="v2node-rust")
    parser.add_argument("--since", default="24 hours ago")
    parser.add_argument("--min-ratio", type=float, default=0.95)
    parser.add_argument("--min-samples", type=int, default=24)
    parser.add_argument("--min-span-hours", type=float, default=0.0)
    parser.add_argument("--required-mode", choices=("Off", "Optional", "Required"))
    args = parser.parse_args()
    if not 0.0 <= args.min_ratio <= 1.0:
        parser.error("--min-ratio must be between 0 and 1")
    if args.min_samples < 2:
        parser.error("--min-samples must be at least 2")
    if args.min_span_hours < 0.0:
        parser.error("--min-span-hours must be non-negative")
    if args.journal_file and str(args.journal_file) == "-":
        text = sys.stdin.read()
    elif args.journal_file:
        text = args.journal_file.read_text(encoding="utf-8", errors="replace")
    else:
        text = subprocess.check_output(
            ["journalctl", "-u", args.unit, "--since", args.since, "--no-pager"],
            text=True,
        )
    report = build_report(
        parse_snapshots(text),
        args.min_ratio,
        args.min_samples,
        args.min_span_hours,
        args.required_mode,
    )
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if report["ok"] else 2


if __name__ == "__main__":
    sys.exit(main())
