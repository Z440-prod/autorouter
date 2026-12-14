"""The Fusion MCP server in Rust behaves as the Python server does for a claiming session."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fixture_guard import guarded  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("AUTOROUTER_TEST_BINARY") or ROOT / "runtime/target/release/autorouter-runtime")
CHECK = "python3 -c 'import a, b; assert (a.VALUE, b.VALUE) == (10, 20)'"
MOCK = {
    "investigate": {"calls": [], "reply": {"summary": "Both values are wrong", "plan": ["set them"],
                                           "needs_changes": True, "blockers": []}},
    "implement": {"calls": [{"tool": "write_file", "args": {"path": "a.py", "content": "VALUE = 10\n"}}],
                  "reply": {"summary": "Set a", "findings": [], "blockers": [], "next_action": "Debug."}},
}
FIX = {"summary": "Set b too", "findings": ["b was wrong"], "blockers": [],
       "edits": [{"repo": "main", "path": "b.py", "action": "write", "text": "VALUE = 20\n"}]}
WORKERS = {"tasks": [{"id": "one", "objective": "Set a to 10", "files": ["a.py"], "depends_on": []},
                     {"id": "two", "objective": "Set b to 20", "files": ["b.py"], "depends_on": []}]}


@unittest.skipUnless(BINARY.is_file() and subprocess.run(["which", "bwrap"], capture_output=True).returncode == 0,
                     "needs the release build and Bubblewrap")
class NativeMcp(unittest.TestCase):
    maxDiff = None

    def both(self, script):
        python, native = self.session(False, script), self.session(True, script)
        self.assertEqual(sorted(python), sorted(native))
        for step in python:
            self.assertEqual(python[step], native[step], step)
        return native

    def session(self, native, script):
        base = Path(self.enterContext(guarded(".velocity-mcp-")))
        repo = base / "repo"
        repo.mkdir()
        for name, text in {"a.py": "VALUE = 1\n", "b.py": "VALUE = 2\n"}.items():
            (repo / name).write_text(text)
        git = {"PATH": os.environ["PATH"], "HOME": str(base), "GIT_CONFIG_GLOBAL": os.devnull,
               "GIT_AUTHOR_DATE": "2026-01-01T00:00:00+00:00", "GIT_COMMITTER_DATE": "2026-01-01T00:00:00+00:00"}
        for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "base"]):
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=repo,
                           env=git, check=True)
        (base / "mock.json").write_text(json.dumps(MOCK))
        (base / "workers.json").write_text(json.dumps(WORKERS))
        env = {"PATH": os.environ["PATH"], "HOME": str(base), "LANG": "C.UTF-8", "AUTOROUTER_CONTEXT": "0",
               "AUTOROUTER_HOME": str(base / "state"), "XDG_STATE_HOME": str(base / "xdg"),
               "AUTOROUTER_RELEASE": str(ROOT), "PYTHONPATH": str(ROOT / "src")}
        program = ([str(BINARY), "fusion-mcp"] if native else [sys.executable, "-m", "autorouter.fusion_mcp"])
        self.env = env
        self.program = program
        self.cli = [str(BINARY)] if native else [sys.executable, "-m", "autorouter.fusion_cli"]
        server = subprocess.Popen(program, cwd=repo, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  text=True)
        number = [0]

        def rpc(method, **params):
            number[0] += 1
            server.stdin.write(json.dumps({"jsonrpc": "2.0", "id": number[0], "method": method,
                                           "params": params}) + "\n")
            server.stdin.flush()
            return json.loads(server.stdout.readline())

        def tool(name, **arguments):
            result = rpc("tools/call", name="fusion_" + name, arguments=arguments)["result"]
            text = result["content"][0]["text"]
            if result["isError"]:  # the class of an error is part of the message only for refusals
                return {"refused": re.sub(r"^\w+(Error|Invalid): ", "", text)}
            return json.loads(text)

        def run(*args):
            done = subprocess.run([str(BINARY), "run", *args], cwd=repo, env=env, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=120)
            self.assertTrue(done.stdout, done.stderr)
            return json.loads(done.stdout)

        try:
            record = script(rpc, tool, run, base)
        finally:
            server.stdin.close()
            server.wait(timeout=30)
            server.stdout.close()
        return self.normalize(record, base)

    def normalize(self, record, base):
        names = {}

        def text(value):
            value = value.replace(str(base), "<base>")
            value = re.sub(r"\b[0-9a-f]{64}\b", "<sha256>", value)
            for size, kind in ((40, "commit"), (24, "task"), (12, "short")):
                value = re.sub(rf"\b[0-9a-f]{{{size}}}\b",
                               lambda m: names.setdefault(m[0], f"<{kind}{len(names)}>"), value)
            return value

        def walk(value):
            if isinstance(value, dict):
                return {text(k): "<volatile>" if k in {"claim_token", "seconds", "elapsed"} else walk(v)
                        for k, v in sorted(value.items())}
            if isinstance(value, list):
                return [walk(v) for v in value]
            return text(value) if isinstance(value, str) else value

        return walk(record)

    def test_a_claude_role_from_listing_to_verified_publication(self):
        def script(rpc, tool, run, base):
            record = {"initialize": rpc("initialize", protocolVersion="2025-01-01"),
                      "tools": rpc("tools/list"), "ping": rpc("ping"), "bad method": rpc("nope")}
            first = run("--provider", "mock", "--mock", str(base / "mock.json"), "--quiet", "--agent", "on",
                        "--verify", CHECK, "--claude", "debugging", "Set the values")
            task, node = first["id"], "claude-debugging"
            record["paused"] = first["status"]
            record["objectives"] = tool("objectives")
            record["tasks"] = tool("tasks")
            record["memory"] = tool("memory", query="value")
            record["repo"] = tool("repo", task=task)
            record["results before"] = tool("test_results", task=task)
            record["spec"] = tool("task_spec", task=task, node=node)
            record["files"] = tool("files", task=task, node=node, paths=["a.py", "b.py", "missing.py"])
            record["search"] = tool("files", task=task, node=node, query="VALUE")
            record["tree"] = tool("files", task=task, node=node)
            record["unassigned"] = tool("task_spec", task=task, node="implement")
            record["unknown task"] = tool("repo", task="0" * 24)
            record["early submit"] = tool("submit", task=task, node=node, claim_token="x", result=FIX)
            record["early verify"] = tool("request_verification", task=task, node=node)
            claim = tool("claim", task=task, node=node)
            record["claim"] = claim
            record["second claim"] = tool("claim", task=task, node=node)
            token = claim["claim_token"]
            record["finding"] = tool("publish_finding", task=task, node=node, claim_token=token, text="b is wrong")
            record["secret finding"] = tool("publish_finding", task=task, node=node, claim_token=token,
                                            text="password = hunter2hunter2hunter2")
            bad = {**FIX, "edits": [{"repo": "main", "path": "../x", "action": "write", "text": "1"}]}
            record["escaping edit"] = "refused" in tool("submit", task=task, node=node, claim_token=token,
                                                        result=bad)
            record["submit"] = tool("submit", task=task, node=node, claim_token=token, result=FIX)
            record["reused token"] = tool("publish_finding", task=task, node=node, claim_token=token, text="x")
            record["verify"] = tool("request_verification", task=task, node=node)
            record["results"] = tool("test_results", task=task)
            record["after"] = tool("tasks")
            return record
        record = self.both(script)
        self.assertEqual("verified", record["verify"]["status"], record["verify"])

    def test_a_worker_node_and_giving_one_up(self):
        def script(rpc, tool, run, base):
            planned = run("--provider", "mock", "--mock", str(base / "mock.json"), "--quiet", "--plan-only",
                          "--graph", str(base / "workers.json"), "--file", "a.py", "--file", "b.py",
                          "--verify", CHECK, "Set the values")
            task = planned["id"]
            assign = ("from autorouter.fusion_cli import directory_store;from autorouter.fusion_git import "
                      "repository;from autorouter.fusion_mcp import Assignments;s=directory_store(repository());"
                      f"[Assignments(s).assign(s.get('{task}'),n) for n in ('one','two')]")
            subprocess.run([sys.executable, "-c", assign], cwd=base / "repo", check=True,
                           env={"PATH": os.environ["PATH"], "HOME": str(base), "PYTHONPATH": str(ROOT / "src"),
                                "AUTOROUTER_HOME": str(base / "state")})
            record = {"tasks": tool("tasks"), "spec": tool("task_spec", task=task, node="one"),
                      "files": tool("files", task=task, node="one")}
            token = tool("claim", task=task, node="one")["claim_token"]
            result = {"summary": "Set a", "findings": [], "blockers": [], "next_action": "",
                      "evidence": [], "help_request": {"objective": "", "files": []},
                      "edits": [{"path": "a.py", "action": "write", "text": "VALUE = 10\n"}]}
            record["submit"] = tool("submit", task=task, node="one", claim_token=token, result=result)
            record["verify"] = tool("request_verification", task=task, node="one")
            second = tool("claim", task=task, node="two")["claim_token"]
            record["blocker"] = tool("report_blocker", task=task, node="two", claim_token=second, text="stuck")
            record["after"] = tool("tasks")
            record["released"] = tool("request_handoff", task=task, node="two", claim_token=second)
            return record
        self.both(script)


    def test_b_handoff_export_and_reviewed_import(self):
        def script(rpc, tool, run, base):
            planned = run("--provider", "mock", "--mock", str(base / "mock.json"), "--quiet", "--plan-only",
                          "--graph", str(base / "workers.json"), "--file", "a.py", "--file", "b.py",
                          "--verify", CHECK, "Set the values")
            task = planned["id"]

            def handoff(*args):
                done = subprocess.run([*self.cli, "handoff", "anthropic", task, *args], cwd=base / "repo",
                                      env=self.env, capture_output=True, text=True, timeout=60,
                                      stdin=subprocess.DEVNULL)
                return json.loads(done.stdout) if done.returncode == 0 else \
                    {"refused": done.stderr.strip().replace("Invalid: ", "")}

            reply = {"summary": "Set a", "findings": [], "blockers": [], "next_action": "", "evidence": [],
                     "help_request": {"objective": "", "files": []},
                     "edits": [{"path": "a.py", "action": "write", "text": "VALUE = 10\n"}]}
            (base / "reply.json").write_text("```json\n" + json.dumps(reply) + "\n```\n")
            packet = base / "packet.json"
            return {"task": handoff(), "node": handoff("--node", "one"),
                    "unknown": handoff("--node", "three"),
                    "written": handoff("--out", str(packet)), "packet": json.loads(packet.read_text()),
                    "overwrite": "refused" in handoff("--out", str(packet)),
                    "import": handoff("--node", "one", "--result", str(base / "reply.json")),
                    "twice": handoff("--node", "one", "--result", str(base / "reply.json")),
                    "after": handoff("--node", "two")}
        self.both(script)

    def test_workspace_scope_and_concurrent_claims(self):
        def script(rpc, tool, run, base):
            repo = base / "repo"
            other = base / "other"
            subprocess.run(["git", "init", "-q", other], env=self.env, check=True)
            planned = run("--provider", "mock", "--mock", str(base / "mock.json"), "--quiet",
                          "--agent", "on", "--verify", CHECK, "--claude", "debugging", "Set the values")
            args = {"task": planned["id"], "node": "claude-debugging"}

            def invoke(cwd, command, **options):
                return subprocess.run(command, cwd=cwd, env=self.env, capture_output=True,
                                      text=True, timeout=30, **options)

            def outside(name, **arguments):
                request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                    "name": "fusion_" + name, "arguments": arguments}}
                result = invoke(other, self.program, input=json.dumps(request) + "\n", check=True)
                return json.loads(result.stdout)["result"]

            listing = outside("tasks", workspace=str(repo), all_workspaces=True)
            self.assertFalse(listing["isError"], listing)
            self.assertEqual(json.loads(listing["content"][0]["text"])["assigned"], [])
            self.assertNotIn(str(repo), json.dumps(listing))
            self.assertNotIn("assigned_in_other_workspaces", json.dumps(listing))
            self.assertTrue(outside("claim", **args)["isError"])
            self.assertTrue(outside("task_spec", **args)["isError"])

            def discover():
                result = invoke(base, [str(BINARY), "handoff", "discover", "--all-workspaces"], check=True)
                return json.loads(result.stdout)

            self.assertEqual(discover(), [{"workspace": str(repo), "awaiting": 1}])
            omitted = invoke(base, [str(BINARY), "handoff", "discover"])
            self.assertNotEqual(omitted.returncode, 0)
            self.assertNotIn(str(repo), omitted.stdout + omitted.stderr)

            def claim():
                request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                           "params": {"name": "fusion_claim", "arguments": args}}
                done = invoke(repo, self.program, input=json.dumps(request) + "\n", check=True)
                return json.loads(done.stdout)["result"]

            with ThreadPoolExecutor(max_workers=2) as workers:
                claims = list(workers.map(lambda _: claim(), range(2)))
            winners = [json.loads(c["content"][0]["text"]) for c in claims if not c["isError"]]
            self.assertEqual(len(winners), 1)
            token = winners[0]["claim_token"]
            self.assertTrue(outside("publish_finding", **args, claim_token=token, text="local-only")["isError"])
            self.assertEqual(tool("tasks")["assigned"][0]["status"], "claimed")
            self.assertEqual(discover(), [])
            return {}

        self.both(script)


if __name__ == "__main__":
    unittest.main()
