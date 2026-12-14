from concurrent.futures import ThreadPoolExecutor
import os
import runpy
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

    def test_rust_oracle_distinguishes_build_errors_and_accepts_adapter_alternatives(self):
        suite = runpy.run_path(str(SCRIPT))
        task = next(task for task in suite["T"] if task["name"] == "rs-refactor-iter")
        cases = [
            ("pub fn evens(", "compilation_failed"),
            ("pub fn evens(v: &[i32]) -> Vec<i32> { v.iter().copied().collect() }", "verification_failed"),
            (task["files"]["lib.rs"].replace("0..v.len()", "0 .. v.len()"), "verification_failed"),
            ("pub fn evens(v: &[i32]) -> Vec<i32> {\n"
             "    // Replaces the old 0..v.len() loop.\n"
             "    v.iter().filter_map(|&x| (x % 2 == 0).then_some(x)).collect()\n}", "passed"),
            ("pub fn evens(v: &[i32]) -> Vec<i32> {\n"
             "    v.iter().fold(Vec::new(), |mut acc, &x| { if x % 2 == 0 { acc.push(x); } acc })\n}", "passed"),
        ]
        with tempfile.TemporaryDirectory(dir=suite["SUITE"]) as scratch, ThreadPoolExecutor(2) as workers:
            repo = Path(scratch) / "fixture"
            suite["materialize"](task, repo)
            for source, expected in cases:
                with self.subTest(expected=expected, source=source):
                    (repo / "lib.rs").write_text(source)
                    for status, details in workers.map(lambda _: suite["oracle"](task, repo), range(2)):
                        self.assertEqual(status, expected, details)
                    self.assertFalse(list(repo.glob("oracle-*")))

    def test_live_run_is_refused_without_an_explicit_call_budget(self):
        with tempfile.TemporaryDirectory() as results:  # recorded live cells must not change the outcome
            r = subprocess.run([sys.executable, str(SCRIPT), "run", "--tasks", "feat-lru", "--arms", "B"],
                               capture_output=True, text=True, timeout=60, env={**os.environ, "FUSION_BENCH_DIR": results})
        self.assertEqual(r.returncode, 1)
        self.assertIn("Nothing was run", r.stdout)


if __name__ == "__main__":
    unittest.main()
