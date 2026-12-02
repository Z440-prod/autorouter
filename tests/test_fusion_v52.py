"""V5.2: native-session reservation, handoff prompt and receipts, specification deduplication."""
import json
import subprocess
import sys
import unittest

from test_fusion_v5 import Base, Lines


class NativeCollaboration(Base):
    def plan(self, objective="Make tests pass"):
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--plan-only", "--quiet", "--provider", "mock",
                              "--mock", str(self.work / "fixture.json"), "--graph", str(self.work / "plan.json"),
                              "--file", "a.py", "--file", "b.py", "--verify", "python3 -m unittest -q", objective],
                             capture_output=True, text=True, cwd=self.repo, env=self.env, check=True)
        return json.loads(out.stdout)["id"]

    def code(self, text):
        return subprocess.run([sys.executable, "-c", text], cwd=self.repo, env=self.env, check=True,
                              capture_output=True, text=True).stdout

    def assign(self, task, node):
        self.code("from autorouter.fusion_cli import directory_store;from autorouter.fusion_git import repository;"
                  "from autorouter.fusion_mcp import Assignments;s=directory_store(repository());"
                  f"Assignments(s).assign(s.get('{task}'),'{node}')")

    def test_automatic_provider_never_executes_a_native_node(self):
        task = self.plan()
        self.assign(task, "a")
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--resume", task, "--quiet",
                              "--mock", str(self.work / "fixture.json")], cwd=self.repo, env=self.env,
                             capture_output=True, text=True)
        state = json.loads(out.stdout)
        self.assertEqual(state["nodes"]["a"]["status"], "pending", out.stdout[-600:])
        self.assertFalse([x for x in state["attempts"] if x["node"] == "a"])
        self.assertIn("native Claude session on: a", state["error"])

    def test_native_node_completes_after_automatic_nodes_and_is_verified_together(self):
        from autorouter.fusion_git import verify
        if verify(["true"], self.repo, self.work / "preflight.log", 5).exit_code:
            self.skipTest("Bubblewrap unavailable")
        task = self.plan()
        self.assign(task, "b")
        subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--resume", task, "--quiet", "--mock",
                        str(self.work / "fixture.json")], cwd=self.repo, env=self.env, capture_output=True, text=True)
        result = (self.work / "fixture.json").read_text()
        out = json.loads(self.code(
            "import json;from autorouter.fusion_mcp import Server;s=Server();"
            f"t={{'task':'{task}','node':'b'}};token=s.t_claim(t)['claim_token'];"
            f"s.t_submit({{**t,'claim_token':token,'result':json.loads({result!r})['b']}});"
            "print(json.dumps(s.t_request_verification(t)))"))
        self.assertEqual(out["status"], "verified", out)

    def test_native_spec_instruction_receipts_and_deduplication(self):
        task = self.plan("Make tests pass. " + "Requirement detail. " * 120)
        for node in ("a", "b"):
            self.assign(task, node)
        got = json.loads(self.code(
            "import json;from autorouter.fusion_mcp import Server;s=Server();"
            f"t={{'task':'{task}','node':'a'}};a=s.t_task_spec(t);b=s.t_task_spec({{**t,'node':'b'}});"
            "c=s.t_task_spec({**t,'node':'b','full':True});"
            "n=s.store.db.execute('select count(*), min(bytes) from fusion_handoff_bytes').fetchone();"
            "print(json.dumps([a,b,c,list(n)]))"))
        first, second, full, receipts = got
        self.assertNotIn("Do not execute tools", first["prompt"]["instruction"])
        self.assertEqual(next(iter(first["prompt"])), "parent_objective")
        self.assertGreater(len(first["prompt"]["parent_objective"]), 1000)
        self.assertIn("Unchanged specification", second["prompt"]["parent_objective"])
        self.assertEqual(full["prompt"]["parent_objective"], first["prompt"]["parent_objective"])
        self.assertEqual(receipts[0], 3)
        self.assertGreater(receipts[1], 0)
        self.assertTrue(first["acceptance_files"], first)


class LocalAndRetrieval(Base):
    def test_local_adapter_disables_thinking(self):
        from unittest import mock
        from autorouter import providers
        with mock.patch.object(providers, "cancellable_post", return_value={"choices": [{"message": {"content": "{}"}}]}) as post:
            providers.Local("http://127.0.0.1:1/v1").run("p", {}, "m", None, 10)
        self.assertEqual(post.call_args[0][1]["chat_template_kwargs"], {"enable_thinking": False})

    def test_relevant_context_finds_a_file_by_symbol_not_only_by_name(self):
        from pathlib import Path
        from unittest import mock
        from autorouter import fusion
        from autorouter.fusion_git import Project, ref
        (self.repo / "zz.py").write_text("def reconcile_ledger():\n    return 1\n")
        for argv in (["add", "zz.py"], ["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-qm", "z"]):
            subprocess.run(["git", "-C", str(self.repo), *argv], check=True)
        root = Path(self.repo).resolve()
        with mock.patch.dict("os.environ", {"AUTOROUTER_HOME": self.env["AUTOROUTER_HOME"]}):
            self.assertIn("zz.py", fusion.relevant_context(Project(root, ref(root)), "reconcile ledger totals"))


if __name__ == "__main__":
    unittest.main()
