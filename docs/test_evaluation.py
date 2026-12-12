import json
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path


class EvaluationTests(unittest.TestCase):
    def setUp(self):
        self.compare = runpy.run_path("script/verify")["compare_runs"]
        self.before = dict(host="lab", profile="release", workload="idle", units="MiB",
                           samples=[200, 110, 100])

    def test_incomparable_runs(self):
        for key in ("host", "profile", "workload", "units"):
            with self.subTest(key=key):
                result = self.compare(self.before, {**self.before, key: "other"})
                self.assertEqual(result["status"], "BLOCKED")
                self.assertNotIn("delta", result)

    def test_invalid_measurements(self):
        for samples in (None, [1, 2], [1, 2, True], [1, "2", 3], [1, 2, float("nan")]):
            with self.subTest(samples=samples):
                result = self.compare(self.before, dict(self.before, samples=samples))
                self.assertEqual(result["status"], "BLOCKED")
        self.assertEqual(self.compare({}, {})["status"], "BLOCKED")

    def test_compare_cli(self):
        with tempfile.TemporaryDirectory() as directory:
            before = Path(directory) / "before.json"
            after = Path(directory) / "after.json"
            before.write_text(json.dumps(self.before))
            for data, code in [(dict(self.before, samples=[100, 99, 120, 102]), 0),
                               (dict(self.before, profile="debug"), 2), (None, 2)]:
                after.write_text(json.dumps(data) if data else "{")
                result = subprocess.run(["./script/verify", "compare", before, after],
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, code, result.stderr)
                report = json.loads(result.stdout)
                if code:
                    self.assertEqual(report["status"], "BLOCKED")
                else:
                    self.assertEqual(report["status"], "PASS")
                    self.assertEqual(report["delta"], -9)
