"""Unrestricted mode removes AutoRouter's counters, not its progress detection or security boundaries."""
import tempfile
import unittest
from pathlib import Path

from autorouter import fusion, fusion_agent as fa, fusion_cli, fusion_policy


def options(*argv):
    parsed = fusion_cli.parser().parse_args(["run", *argv])
    parsed.provided = {a.split("=")[0] for a in argv if a.startswith("--")}
    return parsed


class UnrestrictedTests(unittest.TestCase):
    def test_flag_lifts_every_task_counter_even_for_constrained_runs(self):
        for argv in (["--unrestricted"], ["--budget", "unrestricted", "--file", "a.py"]):
            o = options(*argv)
            fusion_cli.apply_budget(o, "fix it")
            self.assertGreaterEqual(o.max_tokens, 10**12)
            self.assertGreaterEqual(o.max_calls, 10**6)
            self.assertEqual(o.max_objective, 1_048_576)
            self.assertFalse(o.allow_paid)
            self.assertEqual(o.jobs, 2)  # concurrency stays as configured

    def test_paid_usage_is_never_uncapped(self):
        with self.assertRaisesRegex(ValueError, "paid"):
            fusion_cli.apply_budget(options("--unrestricted", "--allow-paid"), "x")

    def test_phase_budgets_do_not_apply(self):
        attempts = [{"role": "plan"}] * 5
        state = {"limits": {"calls": 99, "tokens": 10, "unrestricted": True}, "attempts": attempts,
                 "policy": {"phase_calls": {"planning": 1}}}
        self.assertTrue(fusion_policy.phase_available(state, "plan", 100, lambda a: 100))
        del state["limits"]["unrestricted"]
        self.assertFalse(fusion_policy.phase_available(state, "plan", 100, lambda a: 100))

    def test_lack_of_progress_stops_repair(self):
        run = fusion.Run.__new__(fusion.Run)
        bench = type("B", (), {"overlay": {}})()
        history = []
        for i in range(fusion.STALL_ROUNDS):  # new candidates, same failure with different timings
            bench.overlay = {"main": {"a.py": str(i)}}
            self.assertFalse(run.stalled(history, [{"output": f"boom in {i}.5s"}], bench))
        bench.overlay = {"main": {"a.py": "last"}}
        self.assertTrue(run.stalled(history, [{"output": "boom in 9.1s"}], bench))
        history = []
        bench.overlay = {"main": {"a.py": "A"}}
        self.assertFalse(run.stalled(history, [{"output": "x"}], bench))
        self.assertTrue(run.stalled(history, [{"output": "y"}], bench))  # an already failed candidate came back

    def test_identical_tool_calls_are_called_out_then_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            bench = fa.Workbench({}, Path(temporary), persist=False, max_calls=10**6)
            bench.t_list_files = lambda repo="main", prefix="": "a.py"
            results = [bench.call("list_files", {}) for _ in range(9)]
            self.assertIn("Change approach", results[3][1])
            self.assertTrue(results[7][0])
            self.assertEqual(results[8][0], False)
            self.assertIn("Loop detected", results[8][1])


if __name__ == "__main__":
    unittest.main()
