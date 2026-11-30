#!/usr/bin/env python3
"""Summarize privacy-safe MClash WS baseline exports."""

import argparse
import json
import math
import sys
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

STAGES = (
    "dns_duration_ms",
    "tcp_connect_duration_ms",
    "tls_handshake_duration_ms",
    "ws_upgrade_duration_ms",
    "vless_auth_duration_ms",
    "first_byte_duration_ms",
)
DIMENSIONS = ("access_network", "radio", "carrier", "address_family", "client_version")
FORBIDDEN_KEYS = {
    "secret",
    "token",
    "capability",
    "uuid",
    "target",
    "target_address",
    "server",
    "host",
    "ssid",
    "bssid",
    "imsi",
    "phone",
    "phone_number",
    "latitude",
    "longitude",
}


def reject_sensitive_keys(value: object, path: str = "$") -> None:
    if isinstance(value, dict):
        for key, child in value.items():
            normalized = key.lower().replace("-", "_")
            if normalized in FORBIDDEN_KEYS:
                raise ValueError(f"forbidden key at {path}.{key}")
            reject_sensitive_keys(child, f"{path}.{key}")
    elif isinstance(value, list):
        for index, child in enumerate(value):
            reject_sensitive_keys(child, f"{path}[{index}]")


def extract_records(document: object) -> list[dict]:
    if isinstance(document, list):
        records = []
        for item in document:
            records.extend(extract_records(item))
        return records
    if not isinstance(document, dict):
        raise ValueError("root must be a JSON object or array")
    if "recent" in document:
        recent = document["recent"]
        if not isinstance(recent, list):
            raise ValueError("recent must be an array")
        return [record for record in recent if isinstance(record, dict)]
    if "records" in document:
        records = document["records"]
        if not isinstance(records, list):
            raise ValueError("records must be an array")
        return [record for record in records if isinstance(record, dict)]
    if "connect_result" in document:
        return [document]
    raise ValueError("no connection records found")


def percentile(sorted_values: list[float], quantile: float) -> float:
    if not sorted_values:
        return 0.0
    index = math.floor((len(sorted_values) - 1) * quantile + 0.5)
    return sorted_values[min(index, len(sorted_values) - 1)]


def stage_summary(records: list[dict]) -> dict:
    output = {}
    for stage in STAGES:
        values = sorted(
            float(record[stage])
            for record in records
            if isinstance(record.get(stage), (int, float)) and math.isfinite(record[stage])
        )
        output[stage] = {
            "count": len(values),
            "p50_ms": percentile(values, 0.50),
            "p95_ms": percentile(values, 0.95),
            "p99_ms": percentile(values, 0.99),
        }
    return output


def summarize(records: list[dict]) -> dict:
    if not records:
        raise ValueError("no connection records found")
    succeeded = sum(record.get("connect_result") == "success" for record in records)
    timestamps = sorted(
        timestamp
        for record in records
        if (timestamp := parse_timestamp(record)) is not None
    )
    summary = {
        "records": len(records),
        "succeeded": succeeded,
        "failed": len(records) - succeeded,
        "failure_rate": (len(records) - succeeded) / len(records),
        "stages": stage_summary(records),
        "ech_status": dict(Counter(str(record.get("ech_status", "unknown")) for record in records)),
        "alpn": dict(Counter(str(record.get("alpn", "unknown")) for record in records)),
        "groups": {},
    }
    if timestamps:
        summary["first_timestamp"] = timestamps[0]
        summary["last_timestamp"] = timestamps[-1]
        summary["span_hours"] = (
            datetime.fromisoformat(timestamps[-1].replace("Z", "+00:00"))
            - datetime.fromisoformat(timestamps[0].replace("Z", "+00:00"))
        ).total_seconds() / 3600.0
    for dimension in DIMENSIONS:
        grouped = defaultdict(list)
        for record in records:
            grouped[str(record.get(dimension, "unknown"))].append(record)
        summary["groups"][dimension] = {
            value: {
                "records": len(items),
                "failed": sum(item.get("connect_result") != "success" for item in items),
                "failure_rate": sum(item.get("connect_result") != "success" for item in items)
                / len(items),
                "stages": stage_summary(items),
            }
            for value, items in sorted(grouped.items())
        }
    return summary


def parse_timestamp(record: dict) -> str | None:
    if "timestamp_ms" in record:
        value = record["timestamp_ms"]
        if not isinstance(value, (int, float)) or isinstance(value, bool):
            raise ValueError("timestamp_ms must be a Unix epoch milliseconds number")
        return (
            datetime.fromtimestamp(value / 1000.0, tz=timezone.utc)
            .isoformat()
            .replace("+00:00", "Z")
        )
    value = record.get("timestamp", record.get("recorded_at"))
    if value is None:
        return None
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return datetime.fromtimestamp(value, tz=timezone.utc).isoformat().replace("+00:00", "Z")
    if isinstance(value, str):
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        if parsed.tzinfo is None:
            parsed = parsed.replace(tzinfo=timezone.utc)
        return parsed.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
    raise ValueError("timestamp must be an ISO-8601 string or Unix epoch number")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("json_file", nargs="?", type=Path)
    args = parser.parse_args()
    try:
        if args.json_file and str(args.json_file) == "-":
            document = json.load(sys.stdin)
        elif args.json_file:
            document = json.loads(args.json_file.read_text(encoding="utf-8"))
        else:
            document = json.load(sys.stdin)
        reject_sensitive_keys(document)
        report = summarize(extract_records(document))
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"ws_baseline_report: {error}", file=sys.stderr)
        return 2
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
