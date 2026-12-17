import json
from pathlib import Path
import tempfile
import unittest

from benchmark_report import Estimate, compare, report


class ReportTests(unittest.TestCase):
    def test_change_requires_both_size_and_separation(self):
        base = Estimate(100, 99, 101)
        self.assertEqual(compare(base, Estimate(105, 103, 107)), ("+5.0%", "**Slower**"))
        self.assertEqual(compare(base, Estimate(90, 86, 94)), ("-10.0%", "Faster"))
        self.assertEqual(compare(base, Estimate(110, 100, 120))[1], "Intervals overlap")
        self.assertEqual(compare(base, Estimate(104, 103, 105))[1], "Within threshold")

    def test_matches_full_ids_and_reports_new_and_missing_rows(self):
        with tempfile.TemporaryDirectory() as tmp:
            a, b = Path(tmp) / "base", Path(tmp) / "candidate"
            for root, names in [(a, ["old", "shared"]), (b, ["shared", "new"])]:
                for i, name in enumerate(names):
                    directory = root / str(i) / "new"
                    directory.mkdir(parents=True)
                    (directory / "benchmark.json").write_text(json.dumps({"full_id": name}))
                    mean = {"point_estimate": 1500,
                            "confidence_interval": {"lower_bound": 1400, "upper_bound": 1600}}
                    (directory / "estimates.json").write_text(json.dumps({"mean": mean}))
            summary = report(a, b)
            self.assertIn("1.5 µs | 1.5 µs | +0.0%", summary)
            self.assertIn("Added", summary)
            self.assertIn("Removed", summary)
            with self.assertRaisesRegex(ValueError, "No Criterion reports"):
                report(a, b / "absent")
