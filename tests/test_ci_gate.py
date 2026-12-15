"""The release gate, release check and retry rule must fail closed."""
from pathlib import Path
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts/ci"))

import gate  # noqa: E402
import release_check  # noqa: E402
import retry  # noqa: E402
import version_check  # noqa: E402

SHA, OTHER = "a" * 40, "b" * 40
GOOD_NEEDS = {name: {"result": "success"} for name in gate.NEEDED}
GOOD_JOBS = [{"name": name, "conclusion": "success"} for name in gate.JOBS]


class GateTests(unittest.TestCase):
    def test_opens_only_when_everything_succeeded(self):
        self.assertEqual(gate.problems(GOOD_NEEDS, GOOD_JOBS), [])

    def test_failed_cancelled_skipped_pending_and_missing_jobs_close_it(self):
        for bad in ("failure", "cancelled", "skipped", "timed_out", None):
            for index in range(len(gate.JOBS)):
                jobs = [dict(job) for job in GOOD_JOBS]
                jobs[index]["conclusion"] = bad
                self.assertTrue(gate.problems(GOOD_NEEDS, jobs), (bad, index))
        for index in range(len(gate.JOBS)):
            self.assertTrue(gate.problems(GOOD_NEEDS, GOOD_JOBS[:index] + GOOD_JOBS[index + 1:]))
        for name in gate.NEEDED:
            self.assertTrue(gate.problems({**GOOD_NEEDS, name: {"result": "failure"}}, GOOD_JOBS))
            self.assertTrue(gate.problems({k: v for k, v in GOOD_NEEDS.items() if k != name}, GOOD_JOBS))

    def test_expected_jobs_match_the_workflow(self):
        text = (ROOT / ".github/workflows/ci.yml").read_text()
        systems = re.search(r"os: \[(.*)\]", text)[1].split(", ")
        pythons = re.findall(r"'([\d.]+)'", re.search(r"python: \[(.*)\]", text)[1])
        matrix = {f"portable ({s}, {p})" for s in systems for p in pythons}
        self.assertEqual(matrix, {j for j in gate.JOBS if j.startswith("portable")})
        self.assertIn("needs: [" + ", ".join(gate.NEEDED) + "]", text)
        self.assertIn("name: " + release_check.GATE, text)
        self.assertNotIn("continue-on-error", text)
        self.assertNotIn("paths", text.split("jobs:")[0])


def run(sha=SHA, branch="main", event="push", status="completed", conclusion="success", number=1):
    return {"id": number, "head_sha": sha, "head_branch": branch, "event": event, "status": status,
            "conclusion": conclusion, "path": release_check.WORKFLOW, "run_number": number}


def jobs(conclusion="success"):
    return lambda _: [{"name": release_check.GATE, "conclusion": conclusion}]


class ReleaseTests(unittest.TestCase):
    def test_a_verified_main_commit_passes(self):
        self.assertEqual(release_check.problems(SHA, "identical", [run()], jobs()), [])
        self.assertEqual(release_check.problems(SHA, "behind", [run()], jobs()), [])

    def test_everything_else_is_refused(self):
        refused = {
            "failed": (SHA, "identical", [run(conclusion="failure")], jobs("failure")),
            "cancelled": (SHA, "identical", [run(conclusion="cancelled")], jobs("cancelled")),
            "pending": (SHA, "identical", [run(status="in_progress", conclusion=None)], jobs(None)),
            "no run": (SHA, "identical", [], jobs()),
            "stale check of another commit": (SHA, "identical", [run(sha=OTHER)], jobs()),
            "only a release-branch run": (SHA, "identical", [run(branch="release/6.0.0")], jobs()),
            "only a pull-request run": (SHA, "identical", [run(event="pull_request")], jobs()),
            "not on main": (SHA, "ahead", [run()], jobs()),
            "diverged": (SHA, "diverged", [run()], jobs()),
            "gate missing": (SHA, "identical", [run()], lambda _: []),
            "short sha": ("a" * 7, "identical", [run()], jobs()),
            "newer failing rerun": (SHA, "identical", [run(), run(conclusion="failure", number=2)], jobs()),
        }
        for name, case in refused.items():
            self.assertTrue(release_check.problems(*case), name)

    def test_tag_and_version_must_agree(self):
        self.assertEqual(version_check.expected("v6.0.0-rc.2"), "6.0.0rc2")
        self.assertEqual(version_check.expected("v6.0.1"), "6.0.1")
        with self.assertRaises(ValueError):
            version_check.expected("latest")


class RetryTests(unittest.TestCase):
    lost = {"name": "portable (macos-15, 3.13)", "conclusion": "cancelled", "steps": [], "runner_name": ""}
    real = {"name": "linux", "conclusion": "failure", "steps": [{"name": "x"}], "runner_name": "r"}
    gate = {"name": retry.GATE, "conclusion": "failure", "steps": [{"name": "x"}], "runner_name": "r"}

    def test_only_never_started_jobs_are_retried_and_not_forever(self):
        self.assertTrue(retry.should_retry(1, [self.lost, self.gate]))
        self.assertFalse(retry.should_retry(retry.MAX_ATTEMPTS, [self.lost, self.gate]))
        self.assertFalse(retry.should_retry(1, [self.lost, self.real, self.gate]))
        self.assertFalse(retry.should_retry(1, [self.real]))
        self.assertFalse(retry.should_retry(1, [self.gate]))
        self.assertFalse(retry.should_retry(1, [{**self.lost, "steps": [{"name": "x"}], "runner_name": "r"}]))


if __name__ == "__main__":
    unittest.main()
