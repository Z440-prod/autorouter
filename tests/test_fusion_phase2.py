"""Regression cases for managed Fusion trust boundaries and empirical routing."""
import importlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from autorouter.fusion import pick_model, project_excerpt, source_context
from autorouter.fusion_git import git
from autorouter.fusion_policy import classify, measured_preference
from autorouter.fusion_protocol import HANDOFF, decode, graph
from autorouter.providers import Codex, ProviderError, included_usage
from autorouter.rpc import RPC

fixtures = importlib.import_module("test_fusion")


class BoundaryTests(unittest.TestCase):
    setUp = fixtures.FusionTests.setUp
    cli = fixtures.FusionTests.cli
    sandbox = fixtures.FusionTests.sandbox

    def test_writer_cannot_change_script_or_module_oracle(self):
        (self.repo / "acceptance.py").write_text("raise SystemExit(1)\n")
        git(self.repo, "add", "acceptance.py")
        git(self.repo, "commit", "-qm", "oracle")
        self.fixture.write_text("{}")
        for command in ("python3 ./acceptance.py", "python3 -m acceptance"):
            code, output = self.cli("run", "--provider", "mock", "--mock", str(self.fixture),
                                    "--file", "acceptance.py", "--verify", command, "Fix the code")
            self.assertEqual(code, 1)
            self.assertIn("protected", output)

    def test_child_budget_and_failed_attempt_deduplication(self):
        policy = self.directory / "policy.json"
        policy.write_text('{"phase_calls":{"review":0}}')
        self.fixture.write_text("{}")
        code, result = self.cli("run", "--provider", "mock", "--mock", str(self.fixture),
                                "--policy", str(policy), "--quiet", "Explain the repository")
        self.assertEqual(code, 2)
        self.assertEqual(result["usage_total"]["calls"], 0)
        self.assertIn("phase budget", result["nodes"]["work"]["error"])
        self.fixture.write_text(json.dumps({"work": {"summary": "bad schema"}}))
        code, result = self.cli("run", "--provider", "mock", "--mock", str(self.fixture),
                                "--quiet", "Explain the repository")
        self.assertEqual(code, 2)
        code, resumed = self.cli("run", "--resume", result["id"], "--retry-incomplete",
                                 "--mock", str(self.fixture), "--quiet")
        self.assertEqual(code, 2)
        self.assertEqual(resumed["usage_total"]["calls"], 1)
        self.assertIn("identical failed", resumed["nodes"]["work"]["error"])

    def test_advisory_review_cannot_regress_passing_writer(self):
        self.sandbox()
        self.fixture.write_text(json.dumps({
            "work": fixtures.proposal(("a.py", "VALUE = 10\n"), ("b.py", "VALUE = 20\n")),
            "candidate-review": {"findings": [], "edits": [{"path": "a.py", "text": "VALUE = 0"}]},
        }))
        code, result = self.cli("run", "--provider", "mock", "--mock", str(self.fixture),
                                "--review", "same", "--file", "a.py", "--file", "b.py",
                                "--verify", "python3 -m unittest -q", "--quiet", "Change a and b")
        self.assertEqual(code, 0)
        self.assertEqual(result["review"]["status"], "unavailable")
        self.assertEqual(result["attempts"][-1]["failure"], "invalid_output")
        self.assertEqual(git(self.repo, "show", result["branch"] + ":a.py").stdout, b"VALUE = 10\n")

    def test_stale_git_bound_memory_is_filtered(self):
        from types import SimpleNamespace
        from autorouter.hosts import configure
        vault = self.directory / "vault"
        vault.mkdir()
        (vault / "old.md").write_text("---\ngit_revision: " + "1" * 40 + "\n---\n# Saturn stale\n")
        (vault / "current.md").write_text("---\ngit_revision: " + self.base + "\n---\n# Saturn current\n")
        configure(SimpleNamespace(target="codex", write=False, revoke=False, vault=vault,
                                  graph=None, skill=[], catalog=None), self.repo)
        notes = source_context(self.repo, ["openai"], "Saturn", [], 3000, revision=self.base)
        self.assertEqual([x["path"] for x in notes], ["current.md"])
        self.assertEqual(notes[0]["git_revision"], self.base)
        self.assertEqual(len(notes[0]["sha256"]), 64)


class ProtocolTests(unittest.TestCase):
    def test_decoded_secret_in_array_and_structural_ownership(self):
        hostile = fixtures.proposal(findings=["detail\npassword: " + "sample-only"])
        with self.assertRaisesRegex(ValueError, "Credential"):
            decode(json.dumps(hostile), HANDOFF)
        plan = {"tasks": [fixtures.node("main", ["new"]), fixtures.node("sub", ["new/item"])]}
        with self.assertRaisesRegex(ValueError, "overlapping"):
            graph(plan, ["new", "new/item"], [])

    def test_effort_membership_and_sparse_history(self):
        catalog = [{"model": "actual", "defaultReasoningEffort": "max",
                    "supportedReasoningEfforts": [{"reasoningEffort": "low"}]}]
        self.assertEqual(pick_model(catalog, "deep", "repair", None), ("actual", "low"))
        self.assertEqual(set(classify("Fix the authentication regression in the API", ["auth.py"])["labels"]),
                         {"python", "bugfix", "security", "backend"})
        default, cheap = ("actual", "low"), ("cheaper", "low")
        attempts = [{"node": "work", "task_id": str(i), "model": model, "effort": "low",
                     "verified": True, "usage": {"input": size, "output": 20}}
                    for model, size in (("actual", 100), ("cheaper", 50)) for i in range(8)]
        self.assertEqual(measured_preference(attempts[:9], [default, cheap], default), default)
        self.assertEqual(measured_preference(attempts, [default, cheap], default), cheap)
        excerpt = project_excerpt({"text": "# filler\n" * 420 + "def Saturn():\n    return 17\n"}, "Find Saturn")
        self.assertIn("return 17", excerpt["excerpts"][0]["text"])
        self.assertIsNone(excerpt["text"])

    def test_missing_and_expired_auth_fail_closed(self):
        self.assertFalse(included_usage({}))
        with tempfile.TemporaryDirectory() as name:
            adapter = Codex()
            adapter.temp = type("Temp", (), {"name": name, "cleanup": lambda self: None})()
            adapter.rpc = type("Server", (), {"close": lambda self: None})()
            for connection, kind in (("signed-out", "authentication"), ("connected", "allowance")):
                with patch.object(adapter, "status", return_value={"connection": connection, "automatic": False}),                      patch.object(adapter, "connect"):
                    with self.assertRaises(ProviderError) as error:
                        adapter.run("private", {}, "test", None, 100)
                    self.assertEqual(error.exception.kind, kind)
                adapter.rpc = type("Server", (), {"close": lambda self: None})()
            adapter.close()

    def test_malformed_native_frames_and_process_exit(self):
        with tempfile.TemporaryDirectory() as folder:
            entry = Path(folder) / "app"
            entry.write_text("""#!/usr/bin/python3
import json, sys
r = json.loads(sys.stdin.readline())
print('{"method": 17, "params": []}', flush=True)
print(json.dumps({"id": r["id"], "result": {}}), flush=True)
sys.stdin.readline()
sys.stdin.readline()
""")
            entry.chmod(0o700)
            with RPC(binary=str(entry), timeout=2, interactive=False, max_frame=1024) as rpc:
                with self.assertRaisesRegex(RuntimeError, "disconnected"):
                    rpc.call("probe")


if __name__ == "__main__":
    unittest.main()
