"""Fusion V5: structured service protocol, shared MCP server, local service manager. Offline, no inference."""
import http.server
import json
import os
from pathlib import Path
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest

SRC = str(Path(__file__).resolve().parents[1] / "src")
ROOT = Path(__file__).resolve().parents[1]


def isolated_isolation_available():
    return bool(shutil.which("bwrap"))


class Lines:
    """Talk newline-delimited JSON to a child process."""
    def __init__(self, module, cwd, env):
        self.p = subprocess.Popen([sys.executable, "-m", module], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, text=True, cwd=cwd, env=env)
        self.events = []

    def send(self, obj):
        self.p.stdin.write(json.dumps(obj) + "\n"); self.p.stdin.flush()

    def read(self, timeout=30):
        end = time.time() + timeout
        line = self.p.stdout.readline()
        if not line:
            raise EOFError
        return json.loads(line)

    def until(self, pred, timeout=60):
        end = time.time() + timeout
        while time.time() < end:
            m = self.read()
            self.events.append(m)
            if pred(m):
                return m
        raise TimeoutError

    def close(self):
        self.p.kill(); self.p.wait(); self.p.stdin.close(); self.p.stdout.close()


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.addCleanup(self.tmp.cleanup)
        work = Path(self.tmp.name)
        self.repo = Path(subprocess.run([sys.executable, str(ROOT / "scripts/fusion-demo.py"), str(work / "demo")],
                                        capture_output=True, text=True, check=True).stdout.strip())
        self.work = work / "demo"
        (work / "home").mkdir()
        self.env = {"PATH": os.environ["PATH"], "HOME": str(work / "home"), "PYTHONPATH": SRC,
                    "AUTOROUTER_HOME": str(work / "state")}


class ServiceTests(Base):
    def test_protocol_run_events_and_unknown_op(self):
        if not isolated_isolation_available():
            self.skipTest("Bubblewrap unavailable")
        s = Lines("autorouter.fusion_service", self.repo, self.env); self.addCleanup(s.close)
        s.send({"id": 1, "op": "hello"})
        hello = s.until(lambda m: m.get("id") == 1)
        self.assertTrue(hello["ok"]); self.assertEqual(hello["data"]["modes"], ["eco", "auto", "turbo", "deep", "manual"])
        s.send({"id": 2, "op": "nope"})
        self.assertFalse(s.until(lambda m: m.get("id") == 2)["ok"])
        s.send({"id": 3, "op": "run", "prompt": "api_key = sk-abcdefghijklmnopqrstuvwxyz123456"})
        self.assertFalse(s.until(lambda m: m.get("id") == 3)["ok"])
        s.send({"id": 4, "op": "run", "prompt": "Change a and b", "mode": "turbo", "provider": "mock",
                "mock": str(self.work / "fixture.json"), "graph": str(self.work / "plan.json"),
                "files": ["a.py", "b.py"], "verify": ["python3 -m unittest -q"]})
        done = s.until(lambda m: m.get("event") == "task-result")
        self.assertEqual(done["result"]["status"], "verified", done)
        kinds = [e["kind"] for e in s.events if e.get("event") == "task"]
        for k in ("started", "plan-ready", "worker-started", "verification-finished", "branch-published", "finished"):
            self.assertIn(k, kinds)
        snap = [e for e in s.events if e.get("event") == "task"][-1]["task"]
        self.assertEqual(snap["usage_total"]["reported_tokens"]["input"], None)  # unknown stays unknown
        s.send({"id": 5, "op": "diff", "task": done["result"]["id"]})
        diff = s.until(lambda m: m.get("id") == 5)["data"]["text"]
        self.assertIn("+VALUE = 10", diff)
        s.send({"id": 6, "op": "history"})
        self.assertEqual(len(s.until(lambda m: m.get("id") == 6)["data"]), 1)

    def test_probe_events_do_not_block_hello(self):
        s = Lines("autorouter.fusion_service", self.repo, self.env); self.addCleanup(s.close)
        t = time.monotonic()
        s.send({"id": 1, "op": "hello"}); s.until(lambda m: m.get("id") == 1)
        s.send({"id": 2, "op": "providers"}); s.until(lambda m: m.get("id") == 2)
        self.assertLess(time.monotonic() - t, 5)
        seen = set()

        def done(m):  # results may arrive before the reply to `providers`; count everything received so far
            for e in s.events + [m]:
                if e.get("event") == "provider" and e["status"]["connection"] != "probing":
                    seen.add(e["name"])
            return len(seen) == 4
        if not done({}):
            s.until(done, timeout=60)
        self.assertEqual(seen, {"openai", "anthropic", "local", "mock"})


class McpTests(Base):
    def rpc(self, p, method, params=None, mid=[0]):
        mid[0] += 1
        p.send({"jsonrpc": "2.0", "id": mid[0], "method": method, "params": params or {}})
        return p.read()["result"]

    def tool(self, p, name, args):
        r = self.rpc(p, "tools/call", {"name": name, "arguments": args})
        text = r["content"][0]["text"]
        return r["isError"], (text if r["isError"] else json.loads(text))

    def plan(self):
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--plan-only", "--quiet", "--provider", "mock",
                              "--mock", str(self.work / "fixture.json"), "--graph", str(self.work / "plan.json"),
                              "--file", "a.py", "--file", "b.py", "--verify", "python3 -m unittest -q", "Make tests pass"],
                             capture_output=True, text=True, cwd=self.repo, env=self.env, check=True)
        return json.loads(out.stdout)["id"]

    def test_assignment_claim_ownership_and_independent_verification(self):
        if not isolated_isolation_available():
            self.skipTest("Bubblewrap unavailable")
        task = self.plan()
        svc = Lines("autorouter.fusion_service", self.repo, self.env); self.addCleanup(svc.close)
        mcp = Lines("autorouter.fusion_mcp", self.repo, self.env); self.addCleanup(mcp.close)
        names = [t["name"] for t in self.rpc(mcp, "tools/list")["tools"]]
        self.assertEqual(len(names), 14)
        self.assertFalse(any("token" in n or "credential" in n or "secret" in n for n in names))
        err, data = self.tool(mcp, "fusion_tasks", {})
        self.assertEqual(data["assigned"], [])            # nothing assigned: nothing visible
        err, _ = self.tool(mcp, "fusion_claim", {"task": task, "node": "a"})
        self.assertTrue(err)                              # cannot claim an unassigned task
        err, _ = self.tool(mcp, "fusion_task_spec", {"task": task, "node": "a"})
        self.assertTrue(err)
        svc.send({"id": 1, "op": "assign", "task": task, "node": "a"}); self.assertTrue(svc.until(lambda m: m.get("id") == 1)["ok"])
        svc.send({"id": 2, "op": "assign", "task": task, "node": "b"}); svc.until(lambda m: m.get("id") == 2)
        err, claim = self.tool(mcp, "fusion_claim", {"task": task, "node": "a"}); self.assertFalse(err)
        token = claim["claim_token"]
        self.assertTrue(self.tool(mcp, "fusion_claim", {"task": task, "node": "a"})[0])        # no double claim
        err, spec = self.tool(mcp, "fusion_task_spec", {"task": task, "node": "a"})
        self.assertEqual(spec["owned_paths"], ["a.py"])
        err, files = self.tool(mcp, "fusion_files", {"task": task, "node": "a"})
        self.assertTrue(files["files"][0]["writable"])
        self.assertTrue(self.tool(mcp, "fusion_files", {"task": task, "node": "a", "paths": [".git/config"]})[0])
        fixture = json.loads((self.work / "fixture.json").read_text())
        self.assertTrue(self.tool(mcp, "fusion_submit", {"task": task, "node": "a", "claim_token": "wrong", "result": fixture["a"]})[0])
        self.assertTrue(self.tool(mcp, "fusion_submit", {"task": task, "node": "b", "claim_token": token, "result": fixture["b"]})[0])  # token is per node
        stolen = dict(fixture["a"], edits=[{"path": "b.py", "action": "write", "text": "VALUE = 20\n"}])
        self.assertTrue(self.tool(mcp, "fusion_submit", {"task": task, "node": "a", "claim_token": token, "result": stolen})[0])      # unowned path
        self.assertTrue(self.tool(mcp, "fusion_publish_finding", {"task": task, "node": "a", "claim_token": token, "text": "key sk-abcdefghijklmnopqrstuvwxyz123456"})[0])
        self.assertFalse(self.tool(mcp, "fusion_submit", {"task": task, "node": "a", "claim_token": token, "result": fixture["a"]})[0])
        err, early = self.tool(mcp, "fusion_request_verification", {"task": task, "node": "a"})
        self.assertIsNone(early["verified"])               # b unfinished: no verification, no provider call
        err, claim_b = self.tool(mcp, "fusion_claim", {"task": task, "node": "b"})
        self.assertFalse(self.tool(mcp, "fusion_submit", {"task": task, "node": "b", "claim_token": claim_b["claim_token"], "result": fixture["b"]})[0])
        err, done = self.tool(mcp, "fusion_request_verification", {"task": task, "node": "b"})
        self.assertEqual(done["status"], "verified")
        err, res = self.tool(mcp, "fusion_test_results", {"task": task})
        self.assertIn("independent verifier", res["source"])
        self.assertEqual(self.tool(mcp, "fusion_repo", {"task": task})[1]["drifted"], False)
        self.assertEqual((self.repo / "a.py").read_text(), "VALUE = 1\n")  # working tree untouched

    def test_other_provider_cannot_see_assignments(self):
        task = self.plan()
        svc = Lines("autorouter.fusion_service", self.repo, self.env); self.addCleanup(svc.close)
        svc.send({"id": 1, "op": "assign", "task": task, "node": "a"}); svc.until(lambda m: m.get("id") == 1)
        env = dict(self.env, FUSION_MCP_PROVIDER="openai")
        mcp = Lines("autorouter.fusion_mcp", self.repo, env); self.addCleanup(mcp.close)
        self.assertEqual(self.tool(mcp, "fusion_tasks", {})[1]["assigned"], [])
        self.assertTrue(self.tool(mcp, "fusion_claim", {"task": task, "node": "a"})[0])


class LocalServiceTests(Base):
    def test_settings_validation_and_capabilities_do_not_start_anything(self):
        env = dict(os.environ, AUTOROUTER_HOME=self.env["AUTOROUTER_HOME"], PYTHONPATH=SRC, ANC_LOCAL=str(self.work), AUTOROUTER_VULKAN_DIR=str(self.work))
        import socket
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0)); free = sock.getsockname()[1]
        code = ("import json;from autorouter import local_service as L;"
                f"print(json.dumps([L.configure(threads=4, port={free})['threads'], L.status()['state'], L.capabilities()['model']]));"
                "\ntry:\n L.configure(context=0)\nexcept ValueError: print('rejected')")
        out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env).stdout.splitlines()
        self.assertEqual(json.loads(out[0]), [4, "offline", None]); self.assertEqual(out[1], "rejected")

    def test_start_refuses_duplicate_when_endpoint_answers_and_never_downloads(self):
        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200); self.end_headers(); self.wfile.write(b"ok")
            def log_message(self, *a): pass
        srv = socketserver.TCPServer(("127.0.0.1", 0), H); self.addCleanup(srv.server_close)
        threading.Thread(target=srv.serve_forever, daemon=True).start(); self.addCleanup(srv.shutdown)
        env = dict(os.environ, AUTOROUTER_HOME=self.env["AUTOROUTER_HOME"], PYTHONPATH=SRC, ANC_LOCAL=str(self.work), AUTOROUTER_VULKAN_DIR=str(self.work))
        code = (f"import json;from autorouter import local_service as L;L.configure(port={srv.server_address[1]});"
                "r=L.start();print(json.dumps(r['note']))")
        out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env)
        self.assertIn("not starting another", out.stdout)
        code = "from autorouter import local_service as L\ntry:\n L.configure(port=1);L.start()\nexcept ValueError as e: print(e)"
        out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env)
        self.assertIn("llama-server not found", out.stdout + out.stderr)

    def test_request_cancellation_closes_connection(self):
        got = {}
        class Hang(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                got["received"] = True
                try:
                    time.sleep(10)
                except Exception:
                    pass
            def log_message(self, *a): pass
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Hang); self.addCleanup(srv.server_close)
        threading.Thread(target=srv.serve_forever, daemon=True).start(); self.addCleanup(srv.shutdown)
        sys.path.insert(0, SRC)
        from autorouter.providers import Interrupted, cancellable_post
        calls = []
        def control():
            calls.append(1)
            if len(calls) > 2:
                raise Interrupted("cancel")
        t = time.monotonic()
        with self.assertRaises(Interrupted):
            cancellable_post(f"http://127.0.0.1:{srv.server_address[1]}/v1/chat/completions", {}, 30, control)
        self.assertLess(time.monotonic() - t, 5)


if __name__ == "__main__":
    unittest.main()
