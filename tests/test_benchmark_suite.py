import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "benchmark-suite.py"


class SuiteTests(unittest.TestCase):
    def test_every_fixture_fails_before_and_passes_after_the_reference_fix(self):
        r = subprocess.run([sys.executable, str(SCRIPT), "validate"], capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("invalid: none", r.stdout)

    def test_live_run_is_refused_without_an_explicit_call_budget(self):
        with tempfile.TemporaryDirectory() as results:  # recorded live cells must not change the outcome
            r = subprocess.run([sys.executable, str(SCRIPT), "run", "--tasks", "feat-lru", "--arms", "B"],
                               capture_output=True, text=True, timeout=60, env={**os.environ, "FUSION_BENCH_DIR": results})
        self.assertEqual(r.returncode, 1)
        self.assertIn("Nothing was run", r.stdout)


if __name__ == "__main__":
    unittest.main()
