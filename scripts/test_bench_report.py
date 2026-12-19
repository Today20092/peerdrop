"""Tests for bench_report.summarize. Run: python -m unittest scripts/test_bench_report.py"""

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from bench_report import MIB, summarize  # noqa: E402


def run(pair, build, seconds, ok=True, size=100 * MIB):
    return {"pair": pair, "build": build, "ok": ok, "seconds": seconds, "bytes": size}


def runs(base, candidate):
    rows = []
    for i, (b, c) in enumerate(zip(base, candidate), 1):
        rows += [run(i, "base", b), run(i, "candidate", c)]
    return rows


class Summarize(unittest.TestCase):
    def test_mixed_payloads(self):
        rows = runs([1.0, 1.0], [1.0, 1.0])
        rows[1]["bytes"] += 1
        self.assertEqual(summarize(rows, 2)["verdict"], "incomplete")

    def test_steady_pass(self):
        report = summarize(runs([1.0, 1.05, 0.98], [1.02, 1.0, 1.04]), 3)
        self.assertEqual(report["verdict"], "pass")
        self.assertTrue(report["passed"])
        self.assertEqual(report["builds"]["base"]["median_seconds"], 1.0)
        self.assertAlmostEqual(report["builds"]["base"]["median_mib_s"], 100.0)
        self.assertAlmostEqual(report["seconds_change"], 0.02)

    def test_slower_candidate_is_regression(self):
        report = summarize(runs([1.0, 1.0, 1.0], [1.2, 1.15, 1.25]), 3)
        self.assertEqual(report["verdict"], "regression")
        self.assertTrue(report["regression"])
        self.assertLess(report["mib_s_change"], -0.1)
        self.assertFalse(report["passed"])

    def test_change_under_ten_percent_passes(self):
        report = summarize(runs([1.0, 1.0], [1.09, 1.09]), 2)
        self.assertFalse(report["regression"])
        self.assertEqual(report["verdict"], "pass")

    def test_noisy_baseline(self):
        report = summarize(runs([1.0, 1.3, 1.0], [1.0, 1.0, 1.0]), 3)
        self.assertTrue(report["noisy"])
        self.assertAlmostEqual(report["base_span"], 0.3)
        self.assertEqual(report["verdict"], "noisy")

    def test_failed_run_never_passes(self):
        rows = runs([1.0, 1.0, 1.0], [1.0, 1.0, 1.0])
        rows[3]["ok"] = False
        report = summarize(rows, 3)
        self.assertEqual(report["failed_pairs"], [2])
        self.assertEqual(report["complete_pairs"], [1, 3])
        self.assertEqual(report["verdict"], "incomplete")
        self.assertFalse(report["passed"])

    def test_missing_and_doubled_runs_are_incomplete(self):
        rows = runs([1.0, 1.0], [1.0, 1.0])[:-1] + [run(1, "base", 1.0)]
        report = summarize(rows, 3)
        self.assertEqual(report["missing_pairs"], [2, 3])
        self.assertEqual(report["failed_pairs"], [1])
        self.assertEqual(report["complete_pairs"], [])
        self.assertIsNone(report["builds"]["base"]["median_seconds"])
        self.assertIsNone(report["seconds_change"])
        self.assertEqual(report["verdict"], "incomplete")

    def test_bad_values_count_as_failed(self):
        rows = runs([1.0, 1.0], [1.0, 1.0])
        rows[0]["seconds"] = 0
        rows[2]["bytes"] = True
        self.assertEqual(summarize(rows, 2)["failed_pairs"], [1, 2])

    def test_single_pair_is_smoke(self):
        report = summarize(runs([1.0], [1.0]), 1)
        self.assertEqual(report["verdict"], "smoke")
        self.assertFalse(report["passed"])

    def test_bad_input_raises(self):
        with self.assertRaises(ValueError):
            summarize([], 0)
        with self.assertRaises(ValueError):
            summarize([run(2, "base", 1.0)], 1)
        with self.assertRaises(ValueError):
            summarize([run(1, "other", 1.0)], 1)


if __name__ == "__main__":
    unittest.main()
