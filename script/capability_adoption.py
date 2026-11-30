#!/usr/bin/env python3
"""Report capability-token adoption from fixed-label journal snapshots."""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

SNAPSHOT_RE = re.compile(r"capability metrics.*CapabilityMetricsSnapshot \{(?P<body>.*)\}")
TIMESTAMP_RE = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z")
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
        if match is None or timestamp is None:
            continue
        values = {
            name: int(value)
            for name, value in re.findall(r"(\w+): (\d+)", match.group("body"))
        }
        if not all(name in values for name in COUNTERS):
            continue
        snapshots.append({"timestamp": timestamp.group(0), **values})
    return snapshots


def latest_segment(snapshots: list[dict]) -> list[dict]:
    if not snapshots:
        return []
    start = 0
    for index in range(1, len(snapshots)):
        if snapshots[index]["requests_total"] < snapshots[index - 1]["requests_total"]:
            start = index
    return snapshots[start:]


def build_report(snapshots: list[dict], min_ratio: float, min_samples: int) -> dict:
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
    return {
        "ok": len(segment) >= min_samples and valid_ratio >= min_ratio,
        "reason": "ok" if len(segment) >= min_samples and valid_ratio >= min_ratio else "gate_not_met",
        "first_timestamp": first["timestamp"],
        "last_timestamp": last["timestamp"],
        "samples": len(segment),
        "min_samples": min_samples,
        "min_ratio": min_ratio,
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
    args = parser.parse_args()
    if args.journal_file and str(args.journal_file) == "-":
        text = sys.stdin.read()
    elif args.journal_file:
        text = args.journal_file.read_text(encoding="utf-8", errors="replace")
    else:
        text = subprocess.check_output(
            ["journalctl", "-u", args.unit, "--since", args.since, "--no-pager"],
            text=True,
        )
    report = build_report(parse_snapshots(text), args.min_ratio, args.min_samples)
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if report["ok"] else 2


if __name__ == "__main__":
    sys.exit(main())
