"""V5.3: agentic exploration through mediated tools. Scripted fixtures test the controller, not model skill."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))

from autorouter.fusion_agent import Workbench
from autorouter.fusion_git import Project, ref, verify
from autorouter.rpc import RPC

spec = importlib.util.spec_from_file_location("acceptance", ROOT / "scripts/acceptance-agentic.py")
acceptance = importlib.util.module_from_spec(spec)
spec.loader.exec_module(acceptance)

FIXES = {
    "ledger/money.py": "import re\n\n\ndef parse_amount(text):\n    m = re.fullmatch(r'(-?)(\\d+)(?:\\.(\\d{1,2}))?', text)\n"
                       "    if not m:\n        raise ValueError(text)\n"
                       "    value = int(m[2]) * 100 + int((m[3] or '').ljust(2, '0'))\n    return -value if m[1] else value\n",
    "ledger/errors.py": "class LedgerError(Exception):\n    pass\n\n\nclass Unbalanced(LedgerError):\n    pass\n",
    "ledger/core.py": acceptance.APP["ledger/core.py"].replace(
        "        for account, cents in lines:", "        if sum(c for _, c in lines):\n            raise Unbalanced(memo)\n"
        "        for account, cents in lines:").replace("class Ledger:", "from .errors import Unbalanced\n\n\nclass Ledger:"),
    "ledger/statement.py": "def statement(ledger, account):\n    total, out = 0, []\n"
                           "    for memo, name, cents in ledger.entries:\n        if name == account:\n"
                           "            total += cents\n            out.append(f'{memo}|{cents}|{total}')\n    return out\n",
}
SCORE = "def score(results):\n    return sum(r is True for r in results) / len(results) if results else 0.0\n"


def call(tool, **args):
    return {"tool": tool, "args": args}


def reply(**extra):
    return {"summary": "done", "findings": [], "blockers": [], "next_action": "", **extra}


def fixture(*writes, blockers=()):
    return {
        "investigate": {"calls": [call("search", query="Unresolved")],
                        "reply": {"summary": "found", "plan": ["fix"], "needs_changes": True, "blockers": []}},
        "implement": {"calls": list(writes), "reply": reply(blockers=list(blockers))},
    }


class Base(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name).resolve()
        subprocess.run([sys.executable, str(ROOT / "scripts/acceptance-agentic.py"), "setup", str(self.work), "--multi"],
                       check=True, capture_output=True)
        self.app, self.bench = self.work / "app", self.work / "bench"
        self.env = {**os.environ, "AUTOROUTER_HOME": str(self.work / "home"), "PYTHONPATH": str(ROOT / "src")}

    def isolated(self):
        if verify(["true"], self.work, self.work / "preflight.log", 5).exit_code:
            self.skipTest("Bubblewrap unavailable")

    def fusion(self, data, *args):
        path = self.work / "fixture.json"
        path.write_text(json.dumps(data))
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--quiet", "--provider", "mock",
                              "--mock", str(path), *args], cwd=self.app, env=self.env, capture_output=True, text=True)
        self.assertTrue(out.stdout, out.stderr)
        return json.loads(out.stdout)


class Tools(Base):
    def workbench(self, **kwargs):
        directory = self.work / "task"
        directory.mkdir(exist_ok=True)
        return Workbench({"main": Project(self.app, ref(self.app))}, directory, **kwargs)

    def test_boundaries(self):
        bench = self.workbench()
        self.assertIn("2026-11-phase-2.md", bench.call("search", {"query": "unresolved"})[1])
        self.assertIn("Phase 2 checkpoint", bench.call("git_history", {})[1])
        for name, args in (("read_file", {"path": "../bench/score.py"}), ("read_file", {"path": ".git/config"}),
                           ("read_file", {"path": ".env"}), ("read_file", {"path": "score.py", "repo": "bench"}),
                           ("write_file", {"path": "tests/test_money.py", "content": ""}),
                           ("write_file", {"path": "conftest.py", "content": ""}),
                           ("write_file", {"path": "unittest.py", "content": ""}),
                           ("write_file", {"path": "x.py", "content": "token='sk-ant-api03-" + "a" * 40 + "'"}),
                           ("shell", {})):
            self.assertFalse(bench.call(name, args)[0], (name, args))
        self.assertTrue(bench.call("write_file", {"path": "tests/test_new.py", "content": "x = 1\n"})[0])
        self.assertEqual(self.workbench().changed(), {"main": ["tests/test_new.py"]})  # checkpoint survives restart
        self.assertFalse((self.app / "tests/test_new.py").exists())

    def test_restricted_scope_and_call_budget(self):
        bench = self.workbench(writable=["ledger/money.py"], max_calls=2)
        self.assertFalse(bench.call("write_file", {"path": "ledger/core.py", "content": ""})[0])
        self.assertTrue(bench.call("list_files", {})[0])
        self.assertIn("budget exhausted", bench.call("list_files", {})[1])

    def test_command_is_isolated_and_discards_writes(self):
        self.isolated()
        bench = self.workbench()
        secret = self.work / "outside.txt"
        secret.write_text("private")
        code = (f"import os,pathlib;print(os.path.exists({str(secret)!r}), os.path.exists({str(self.app)!r}));"
                "pathlib.Path('made.txt').write_text('x')")
        ok, text = bench.call("run_command", {"argv": ["python3", "-c", code]})
        self.assertTrue(ok, text)
        self.assertIn("False False", text)
        self.assertEqual(bench.changed(), {})

    def test_app_server_dynamic_tool_request_is_answered(self):
        server = RPC.__new__(RPC)
        sent = []
        server.send, server.event = sent.append, lambda _: None
        server.messages = __import__("queue").Queue()
        server.messages.put({"id": 7, "method": "item/tool/call", "params": {"tool": "list_files", "threadId": "t"}})
        server.tool_handler = lambda params: (True, params["tool"])
        server.receive(__import__("time").monotonic() + 1)
        self.assertEqual(sent, [{"id": 7, "result": {"success": True, "contentItems": [
            {"type": "inputText", "text": "list_files"}]}}])


class Continuation(Base):
    VERIFY = "python3 -m unittest discover -s tests -q"

    def setUp(self):
        super().setUp()
        self.isolated()

    def test_broad_objective_is_phased_verified_and_published(self):
        writes = [call("write_file", path=p, content=t) for p, t in FIXES.items()]
        state = self.fusion(fixture(*writes), "--verify", self.VERIFY, acceptance.OBJECTIVE)
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual(state["strategy"], "agentic")
        self.assertEqual(list(state["nodes"]), ["investigate", "implement"])
        self.assertEqual(acceptance.grade(self.app, state["branch"], acceptance.CHECK),
                         {"behavior": "pass", "repository_tests": "pass"})
        self.assertEqual((self.app / "ledger/statement.py").read_text(), acceptance.APP["ledger/statement.py"])

    def test_authorized_second_repository(self):
        writes = [call("write_file", path=p, content=t) for p, t in FIXES.items()]
        writes.append(call("write_file", repo="bench", path="score.py", content=SCORE))
        state = self.fusion(fixture(*writes), "--repo", f"bench={self.bench}", "--verify", self.VERIFY, "Continue")
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual(sorted(state["branches"]), ["bench", "main"])
        self.assertEqual(acceptance.grade(self.bench, state["branches"]["bench"], acceptance.BENCH_CHECK),
                         {"behavior": "pass"})

    def test_unregistered_repository_is_a_reported_blocker_after_one_recovery(self):
        state = self.fusion(fixture(call("write_file", repo="bench", path="score.py", content=SCORE),
                                    blockers=["bench repository is not authorized"]), "Continue")
        self.assertEqual(state["status"], "paused")
        self.assertEqual(sum(a["node"] == "implement" for a in state["attempts"]), 2)
        self.assertIn("not authorized", state["error"])
        self.assertEqual(ref(self.bench), subprocess.run(["git", "-C", str(self.bench), "rev-parse", "HEAD"],
                                                         capture_output=True, text=True).stdout.strip())

    def test_unrestricted_run_stops_when_repair_makes_no_progress(self):
        broken = call("write_file", path="ledger/money.py", content="def parse_amount(text):\n    return 0\n")
        state = self.fusion(fixture(broken), "--unrestricted", "--verify", self.VERIFY, "Continue")
        self.assertTrue(state["limits"]["unrestricted"])
        self.assertEqual(state["status"], "failed")
        self.assertNotIn("branch", state)
        self.assertIn("no progress", state["stalled"])
        self.assertLess(sum(a["node"] == "implement" for a in state["attempts"]), 8)

    def test_claiming_success_without_editing_gets_a_repair_round(self):
        state = self.fusion(fixture(), "--verify", "false", "Continue")
        self.assertEqual(state["status"], "failed", state.get("error"))
        self.assertGreater(sum(a["node"] == "implement" for a in state["attempts"]), 1)

    def test_no_edit_is_never_reported_as_verified(self):
        state = self.fusion({**fixture(), "investigate": {"calls": [], "reply": {
            "summary": "nothing to do", "plan": [], "needs_changes": False, "blockers": []}}},
            "--verify", "true", "Continue")
        self.assertEqual(state["status"], "reported", state.get("error"))
        eco = self.fusion(fixture(), "--mode", "eco", "--verify", "true", "Continue the work")
        self.assertEqual(eco["status"], "reported", eco.get("error"))
        self.assertIn("No files were changed", eco["nodes"]["implement"]["handoff"]["summary"])

    def test_a_paused_task_has_no_running_node(self):
        data = fixture()
        del data["implement"]  # the provider fails at the start of implementation
        state = self.fusion(data, "--verify", self.VERIFY, "Continue")
        self.assertIn(state["status"], {"paused", "failed"})
        self.assertNotIn("running", [n["status"] for n in state["nodes"].values()])

    def test_failing_candidate_is_not_published(self):
        broken = call("write_file", path="ledger/money.py", content="def parse_amount(text):\n    return 0\n")
        state = self.fusion(fixture(broken), "--verify", self.VERIFY, "Continue")
        self.assertEqual(state["status"], "failed")
        self.assertNotIn("branch", state)
        self.assertEqual(sum(a["node"] == "implement" for a in state["attempts"]), 3)  # two bounded repairs

    def test_question_stops_after_investigation(self):
        data = fixture()
        data["investigate"]["reply"]["needs_changes"] = False
        state = self.fusion(data, "What is unresolved?")
        self.assertEqual(state["status"], "reported", state.get("error"))
        self.assertEqual([a["node"] for a in state["attempts"]], ["investigate"])
        self.assertEqual(state["tools"]["calls"], 1)

    def test_unverified_changes_are_kept_but_not_published(self):
        state = self.fusion(fixture(call("write_file", path="ledger/money.py", content=FIXES["ledger/money.py"])),
                            "Continue")
        self.assertEqual(state["status"], "reported")
        self.assertNotIn("branch", state)
        self.assertIn("not published", state["unpublished"])

    def test_blocked_one_shot_escalates_once_within_the_same_write_scope(self):
        data = fixture(call("write_file", path="ledger/money.py", content=FIXES["ledger/money.py"]),
                       call("write_file", path="ledger/core.py", content="broken"))
        data["work"] = {"summary": "no source", "edits": [], "findings": [], "evidence": [],
                        "blockers": ["Phase report not supplied"], "next_action": "supply it",
                        "help_request": {"objective": "", "files": []}}
        state = self.fusion(data, "--file", "ledger/money.py", "--verify", self.VERIFY, "Fix amounts")
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual(state["escalated"]["missing"], ["Phase report not supplied"])
        self.assertEqual(state["integration"]["changed"], ["ledger/money.py"])


if __name__ == "__main__":
    unittest.main()
