"""V5.4.1: the two reported failures reproduced offline, preflight, read-only diagnostics and recovery."""
import importlib.util
import json
import os
import sqlite3
import subprocess
import sys
import unittest
import venv

from test_fusion_v53 import ROOT, Base, FIXES, call, fixture

from autorouter import fusion_preflight
from autorouter.fusion_policy import phase_available
from autorouter.fusion_tui import binary
from autorouter.providers import native_binary

try:
    import pyte
except ImportError:
    pyte = None

DIAGNOSE = ("Inspect the current repository, identify the latest checkpoint, discover the toolchains and run the "
            "existing tests.\n\nDo not modify source code. Report the results and any blockers.")


class Intent(unittest.TestCase):
    def test_only_an_unqualified_prohibition_is_read_only(self):
        self.assertEqual(fusion_preflight.intent(DIAGNOSE), (True, True))
        for text in ("Do not modify AutoRouter itself unless a critical defect blocks execution.",
                     "Refactor the parser without changing code behaviour",
                     "Fix it, but do not change files outside src/", "Fix the failing tests"):
            self.assertEqual(fusion_preflight.intent(text), (False, False), text)
        # A question that needs judgement stays read-only but is not answered by tools alone.
        self.assertEqual(fusion_preflight.intent("Explain why the tests are slow. Do not modify any files."),
                         (True, False))
        self.assertEqual(fusion_preflight.intent(DIAGNOSE, diagnostic="off"), (True, False))

    def test_a_retry_restarts_default_phase_calls_but_not_operator_limits_or_tokens(self):
        state = {"policy": {}, "limits": {"calls": 8, "tokens": 300_000}, "attempts": [{"role": "plan", "used": 122_072}]}
        account = lambda a: a["used"]
        self.assertFalse(phase_available(state, "plan", 10_000, account))  # the reported dead end
        state["phase_epoch"] = 1
        self.assertTrue(phase_available(state, "plan", 10_000, account))
        self.assertFalse(phase_available(state, "plan", 180_000, account))  # consumed usage still counts
        state["policy"] = {"phase_calls": {"planning": 1}}
        self.assertFalse(phase_available(state, "plan", 10_000, account))


class Reproductions(Base):
    def database(self):
        return next((self.work / "home").rglob("fusion/tasks.sqlite"))

    def rewrite(self, task, change):
        db = sqlite3.connect(self.database())
        with db:
            state = json.loads(db.execute("SELECT state FROM tasks WHERE id=?", (task,)).fetchone()[0])
            change(state)
            db.execute("UPDATE tasks SET state=? WHERE id=?", (json.dumps(state), task))
        db.close()

    def stored(self, task):
        db = sqlite3.connect(self.database())
        state = json.loads(db.execute("SELECT state FROM tasks WHERE id=?", (task,)).fetchone()[0])
        db.close()
        return state

    def resume(self, task, *extra, data=None):
        path = self.work / "fixture.json"
        path.write_text(json.dumps(data or fixture(*[call("write_file", path=p, content=t) for p, t in FIXES.items()])))
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--quiet", "--provider", "mock",
                              "--mock", str(path), "--resume", task, *extra],
                             cwd=self.app, env=self.env, capture_output=True, text=True)
        return (json.loads(out.stdout) if out.stdout else None), out.stderr

    def test_task_73bff0cf_budget_exhaustion_then_larger_limit(self):
        self.isolated()
        first = self.fusion(fixture(), "--max-tokens", "100000", "Continue development")
        task = first["id"]

        def cancelled_at_budget(state):
            plan = state["attempts"][0]
            plan.update(status="cancelled", failure="cancelled", usage={"input": 120402, "output": 1670, "cached": 83072},
                        error="Task token budget exceeded; the candidate is checkpointed")
            state["attempts"] = [plan]
            state["nodes"] = {"investigate": {**state["nodes"]["investigate"], "status": "running"},
                              "implement": {**state["nodes"]["implement"], "status": "pending"}}
            state["nodes"]["investigate"].pop("handoff", None)
            state.pop("agent_plan", None)
            state.update(status="paused", error="Task token budget exceeded; the candidate is checkpointed")
        self.rewrite(task, cancelled_at_budget)
        for cache in (self.work / "home").rglob("investigations/*.json"):
            cache.unlink()

        result, error = self.resume(task, "--retry-incomplete")  # same 100k limit: say what to do, call nothing
        self.assertIsNone(result)
        self.assertIn("already used 122072", error)
        result, error = self.resume(task, "--retry-incomplete", "--max-tokens", "300000")
        self.assertNotIn("phase budget exhausted", result.get("error") or "", error)
        self.assertEqual([a["role"] for a in result["attempts"]], ["plan", "plan", "implementation"])
        self.assertEqual(result["attempts"][0]["usage"]["input"], 120402)
        self.assertEqual(result["budget"]["limit"], 300000)
        self.assertGreaterEqual(result["budget"]["used"], 122072)
        self.assertEqual(result["usage_total"]["reported_tokens"]["uncached"], 120402 - 83072)

    def test_task_8709a3b7_obsolete_single_strategy(self):
        self.isolated()
        task = self.fusion(fixture(), "Resume development from the latest checkpoint")["id"]

        def as_4_1(state):
            for key in ("orchestration", "agent_allowed", "read_only", "repos"):
                state.pop(key, None)
            state.update(harness="4.1.0", strategy="single", status="paused", error="Unfinished subtasks are checkpointed",
                         nodes={"work": {"id": "work", "objective": state["objective"], "files": [], "depends_on": [],
                                         "status": "blocked"}})
        self.rewrite(task, as_4_1)
        before = self.stored(task)

        for flags in (["--retry-incomplete"], ["--retry-incomplete", "--migrate"]):
            result, error = self.resume(task, *flags)
            self.assertIsNone(result)
            self.assertIn("--restart", error)
            self.assertEqual(self.stored(task), before)  # nothing ran, nothing changed
        result, error = self.resume(task, "--restart")
        self.assertIsNotNone(result, error)
        self.assertNotEqual(result["id"], task)
        self.assertEqual(result["strategy"], "agentic")
        self.assertEqual(result["restarted_from"]["task"], task)
        self.assertEqual(self.stored(task)["status"], "superseded")
        result, error = self.resume(task, "--retry-incomplete")
        self.assertIn("was restarted as", error)

    def test_compatible_older_checkpoint_needs_explicit_migration(self):
        self.isolated()
        task = self.fusion(fixture(blockers=["need input"]), "Continue development")["id"]
        self.rewrite(task, lambda s: (s.pop("orchestration"), s.update(harness="5.4.0")))
        result, error = self.resume(task, "--retry-incomplete")
        self.assertIn("--migrate", error)
        result, error = self.resume(task, "--retry-incomplete", "--migrate")
        self.assertIsNotNone(result, error)
        self.assertEqual((result["id"], result["migrated_from"]), (task, "5.4.0"))


class Recovery(unittest.TestCase):
    def state(self, error, attempts=1):
        return {"id": "t" * 24, "status": "paused", "orchestration": fusion_preflight.ORCHESTRATION, "error": error,
                "limits": {"tokens": 100_000, "calls": 8, "seconds": 100, "context_bytes": 48_000},
                "attempts": [{}] * attempts}

    def test_each_stop_has_an_action_that_can_succeed(self):
        task = "t" * 24
        self.assertEqual(fusion_preflight.recovery(self.state("plan phase budget exhausted"), 90_000)[:2],
                         ["/limits tokens=200000", f"/resume {task}"])
        exhausted = fusion_preflight.recovery(self.state("Task budget exhausted before the next provider call", 8), 10)
        self.assertEqual(exhausted[0], f"/restart {task}")
        self.assertEqual(fusion_preflight.recovery(self.state("Missing dependencies in repository main"))[0],
                         "/toolchain suggested")
        old = {**self.state("x"), "orchestration": None, "strategy": "agentic", "objective": "Fix", "harness": "5.4.0"}
        self.assertEqual(fusion_preflight.recovery(old), [f"/restart {task}", f"/migrate {task}"])


class Preflight(Base):
    def run_task(self, *args, data=None):
        path = self.work / "fixture.json"
        path.write_text(json.dumps(data or fixture()))
        provider = ["--provider", "mock", "--mock", str(path)] if data is not False else []
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--quiet", *provider, *args],
                             cwd=self.app, env=self.env, capture_output=True, text=True)
        self.assertTrue(out.stdout, out.stderr)
        return json.loads(out.stdout)

    def test_diagnostic_runs_tests_with_no_provider_and_no_implementation_phase(self):
        self.isolated()
        result = self.run_task("--toolchain", "none", DIAGNOSE, data=False)
        self.assertEqual((result["strategy"], result["status"]), ("diagnostic", "reported"), result.get("error"))
        self.assertEqual(result["attempts"], [])
        self.assertEqual(list(result["nodes"]), ["diagnose"])
        self.assertEqual(result["providers"], [])
        self.assertTrue(result["verification"])
        self.assertIn("python3 -m unittest", result["nodes"]["diagnose"]["handoff"]["summary"])
        self.assertIn("not called", result["contributions"]["openai"])
        self.assertEqual(subprocess.run(["git", "-C", str(self.app), "status", "--porcelain"],
                                        capture_output=True).stdout, b"")

    def test_missing_toolchain_stops_before_inference_and_resume_picks_up_the_saved_one(self):
        self.isolated()
        venv.create(self.app / ".venv", symlinks=True, with_pip=False)
        (self.app / ".git/info/exclude").write_text(".venv\n")
        result = self.run_task("Continue development")
        self.assertEqual((result["status"], result["attempts"]), ("paused", []))
        self.assertIn("Missing toolchain", result["error"])
        self.assertIn("/toolchain suggested", result["recovery"])
        subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "fusion-workspace", "toolchain", "main",
                        "suggested"], cwd=self.app, env=self.env, check=True, capture_output=True)
        result = self.run_task("--resume", result["id"], "--retry-incomplete")
        self.assertEqual(result["toolchains"], {"main": [str(self.app / ".venv")]})
        self.assertTrue(result["attempts"])
        self.assertTrue(all(c["passed"] for c in result["preflight"]))

    def test_missing_dependency_stops_before_inference(self):
        self.isolated()
        env = self.work / "env"
        venv.create(env, symlinks=True, with_pip=False)
        (self.app / "pytest.ini").write_text("[pytest]\n")
        for args in (["add", "-A"], ["-c", "user.name=u", "-c", "user.email=u@localhost", "commit", "-qm", "ini"]):
            subprocess.run(["git", "-C", str(self.app), *args], check=True)
        result = self.run_task("--toolchain", str(env), "Continue development")
        self.assertEqual((result["status"], result["attempts"]), ("paused", []))
        self.assertIn("Missing dependencies", result["error"])

    @unittest.skipUnless(native_binary("claude"), "Claude Code is not installed")
    def test_an_objective_that_asks_for_claude_gets_a_native_review_of_the_candidate(self):
        self.isolated()
        data = fixture(*[call("write_file", path=p, content=t) for p, t in FIXES.items()])
        result = self.run_task("Continue development and use Claude for independent review", data=data)
        self.assertEqual(result["claude"], ["code-review"])
        self.assertEqual(result["nodes"]["claude-code-review"]["status"], "pending")
        self.assertIn("/fusion-task", result["error"])

    def test_read_only_investigation_has_no_implementation_phase_and_refuses_writes(self):
        self.isolated()
        data = {"investigate": {"calls": [call("write_file", path="ledger/money.py", content="x = 1\n")],
                                "reply": {"summary": "explained", "plan": [], "needs_changes": True, "blockers": []}}}
        result = self.run_task("Explain why money parsing is wrong. Do not modify source code.", data=data)
        self.assertEqual((result["status"], list(result["nodes"])), ("reported", ["investigate"]), result.get("error"))
        self.assertEqual([a["role"] for a in result["attempts"]], ["plan"])
        self.assertEqual(result["tools"]["failed"], 1)
        self.assertNotIn("integration", result)


@unittest.skipUnless(pyte and binary(), "needs the built TUI and pyte")
class Terminal(Base):
    def test_diagnostic_through_the_real_interface_calls_no_provider(self):
        self.isolated()
        spec = importlib.util.spec_from_file_location("capture", ROOT / "scripts/tui-capture.py")
        capture = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(capture)
        env = {"HOME": str(self.work), "PATH": os.environ["PATH"], "PYTHONPATH": str(ROOT / "src"),
               "TERM": "xterm-256color", "AUTOROUTER_HOME": str(self.work / "home"),
               "AUTOROUTER_BACKEND": f"{ROOT}/runtime/target/release/autorouter-runtime fusion-service"}
        term = capture.Term([binary()], 140, 55, env=env, cwd=str(self.app))
        self.addCleanup(lambda: os.kill(term.pid, 9))
        term.pump(2.5)
        term.send("Run the tests. Do not modify source code.", 0.5)
        term.send(b"\r", 10)
        screen = term.text()
        for needle in ("Strategy diagnostic", "not called: deterministic diagnostic", "0 of 100.0k"):
            self.assertIn(needle, screen)
        term.send("/restart", 0.5)
        term.send(b"\r", 1.5)
        self.assertIn("Name the task", term.text())


if __name__ == "__main__":
    unittest.main()
