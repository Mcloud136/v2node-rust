#!/usr/bin/env python3
"""Unit tests for the capability adoption and WS baseline gates."""

import sys
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "script"))

import capability_adoption as adoption
import ws_baseline_report as baseline


def journal_line(timestamp, requests, present, valid, rejected=0, mode="Optional"):
    return (
        f"{timestamp}  INFO v2node_rust::listener: capability metrics "
        f"addr=127.0.0.1:10001 mode={mode} metrics=CapabilityMetricsSnapshot {{ "
        f"requests_total: {requests}, token_present_total: {present}, "
        f"token_valid_total: {valid}, accepted_total: {requests}, "
        f"rejected_total: {rejected}, rejections: {{\"missing\": 0}} }}"
    )


def adoption_series(samples, valid_per_step=96, mode="Optional", step_seconds=62):
    base = datetime(2026, 12, 1, tzinfo=timezone.utc)
    lines = []
    for index in range(samples):
        timestamp = (base + timedelta(seconds=step_seconds * index)).isoformat().replace(
            "+00:00", "Z"
        )
        lines.append(
            journal_line(
                timestamp,
                (index + 1) * 100,
                (index + 1) * 100,
                (index + 1) * valid_per_step,
                mode=mode,
            )
        )
    return "\n".join(lines)


class AdoptionGateTests(unittest.TestCase):
    def test_parses_snapshot_fields(self):
        snapshots = adoption.parse_snapshots(adoption_series(2))
        self.assertEqual(len(snapshots), 2)
        self.assertEqual(snapshots[0]["mode"], "Optional")
        self.assertEqual(snapshots[0]["requests_total"], 100)
        self.assertEqual(snapshots[1]["token_valid_total"], 192)

    def test_gate_passes_at_24h_1400_samples_and_96_percent(self):
        report = adoption.build_report(
            adoption.parse_snapshots(adoption_series(1400)),
            0.95,
            1400,
            24.0,
            "Optional",
        )
        self.assertTrue(report["ok"])
        self.assertEqual(report["samples"], 1400)
        self.assertAlmostEqual(report["token_valid_ratio"], 0.96)
        self.assertGreaterEqual(report["span_hours"], 24.0)
        self.assertEqual(report["modes"], ["Optional"])

    def test_gate_rejects_short_sample_count(self):
        report = adoption.build_report(
            adoption.parse_snapshots(adoption_series(1399)),
            0.95,
            1400,
            24.0,
            "Optional",
        )
        self.assertFalse(report["ok"])
        self.assertEqual(report["reason"], "gate_not_met")
        self.assertEqual(report["samples"], 1399)

    def test_gate_rejects_ratio_below_threshold(self):
        report = adoption.build_report(
            adoption.parse_snapshots(adoption_series(1400, valid_per_step=94)),
            0.95,
            1400,
            24.0,
            "Optional",
        )
        self.assertFalse(report["ok"])
        self.assertAlmostEqual(report["token_valid_ratio"], 0.94)

    def test_gate_requires_expected_mode(self):
        report = adoption.build_report(
            adoption.parse_snapshots(adoption_series(1400, mode="Required")),
            0.95,
            1400,
            24.0,
            "Optional",
        )
        self.assertFalse(report["ok"])
        self.assertEqual(report["modes"], ["Required"])

    def test_gate_reports_insufficient_samples(self):
        report = adoption.build_report(
            adoption.parse_snapshots(adoption_series(1)), 0.95, 1400, 24.0, "Optional"
        )
        self.assertFalse(report["ok"])
        self.assertEqual(report["reason"], "insufficient_samples")

    def test_latest_segment_discards_pre_reset_snapshots(self):
        before = adoption.parse_snapshots(adoption_series(5))
        base = datetime(2026, 12, 2, tzinfo=timezone.utc)
        after = adoption.parse_snapshots(
            "\n".join(
                journal_line(
                    (base + timedelta(seconds=62 * index)).isoformat().replace(
                        "+00:00", "Z"
                    ),
                    (index + 1) * 10,
                    (index + 1) * 10,
                    (index + 1) * 10,
                )
                for index in range(3)
            )
        )
        segment = adoption.latest_segment(before + after)
        self.assertEqual(len(segment), 3)
        self.assertEqual(segment[0]["requests_total"], 10)


class BaselineReportTests(unittest.TestCase):
    def test_rejects_sensitive_keys_at_any_depth(self):
        for document in (
            {"outer": {"HOST": "a"}},
            {"records": [{"Server": "a"}]},
            {"outer": {"secret": "x"}},
        ):
            with self.assertRaises(ValueError):
                baseline.reject_sensitive_keys(document)
        baseline.reject_sensitive_keys({"outer": {"dns_duration_ms": 1}})

    def test_extract_records_accepts_supported_shapes(self):
        record = {"connect_result": "success"}
        self.assertEqual(baseline.extract_records({"recent": [record]}), [record])
        self.assertEqual(baseline.extract_records({"records": [record]}), [record])
        self.assertEqual(baseline.extract_records([record]), [record])
        self.assertEqual(baseline.extract_records(record), [record])
        with self.assertRaises(ValueError):
            baseline.extract_records({"other": []})

    def test_percentile_rounds_half_up(self):
        self.assertEqual(baseline.percentile([1, 2, 3, 4], 0.5), 3)
        self.assertEqual(baseline.percentile(list(range(1, 101)), 0.95), 95)
        self.assertEqual(baseline.percentile([1, 2], 0.5), 2)

    def test_timestamp_ms_and_iso_are_normalized(self):
        milliseconds = baseline.parse_timestamp({"timestamp_ms": 1733000000123})
        self.assertTrue(milliseconds.startswith("2024-11-30T"))
        self.assertTrue(milliseconds.endswith("Z"))
        self.assertEqual(
            baseline.parse_timestamp({"timestamp": "2026-11-30T00:00:00"}),
            "2026-11-30T00:00:00Z",
        )
        self.assertIsNone(baseline.parse_timestamp({}))
        with self.assertRaises(ValueError):
            baseline.parse_timestamp({"timestamp_ms": "bad"})

    def test_summarize_counts_failures_and_groups(self):
        records = [
            {
                "connect_result": "success",
                "access_network": "wifi",
                "timestamp_ms": 1733000000000,
                "dns_duration_ms": 10,
            },
            {
                "connect_result": "failed",
                "access_network": "cellular",
                "timestamp_ms": 1733000060000,
                "dns_duration_ms": 20,
            },
        ]
        summary = baseline.summarize(records)
        self.assertEqual(summary["records"], 2)
        self.assertEqual(summary["succeeded"], 1)
        self.assertEqual(summary["failed"], 1)
        self.assertEqual(summary["failure_rate"], 0.5)
        self.assertAlmostEqual(summary["span_hours"], 1 / 60)
        self.assertEqual(summary["groups"]["access_network"]["wifi"]["records"], 1)
        self.assertEqual(summary["groups"]["access_network"]["cellular"]["failed"], 1)
        with self.assertRaises(ValueError):
            baseline.summarize([])


if __name__ == "__main__":
    unittest.main()
