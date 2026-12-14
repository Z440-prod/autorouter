"""The frontend service in Rust answers the terminal as the Python service does."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fixture_guard import guarded  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "runtime/target/release/autorouter-runtime"
CHECK = "python3 -c 'import a; assert a.VALUE == 10'"
MOCK = {
    "investigate": {"calls": [{"tool": "read_file", "args": {"path": "a.py"}}],
                    "reply": {"summary": "VALUE is wrong", "plan": ["set 10"], "needs_changes": True,
                              "blockers": []}},
    "implement": {"calls": [{"tool": "write_file", "args": {"path": "a.py", "content": "VALUE = 10\n"}}],
                  "reply": {"summary": "Set VALUE", "findings": [], "blockers": [], "next_action": "Merge."}},
}
VOLATILE = {"pid", "uptime", "created", "updated", "wall_seconds", "seconds", "time", "probe_ms", "elapsed",
            "cwd", "bytes", "sha256", "prompt_bytes"}


class Client:
    def __init__(self, command, repo, env):
        self.process = subprocess.Popen(command, cwd=repo, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, text=True)
        self.events, self.number = [], 0
        self.timer = threading.Timer(120, self.process.kill)
        self.timer.start()

    def read(self):
        line = self.process.stdout.readline()
        if not line:
            raise AssertionError("the service ended")
        return json.loads(line)

    def call(self, op, **fields):
        self.number += 1
        self.process.stdin.write(json.dumps({"id": self.number, "op": op, **fields}) + "\n")
        self.process.stdin.flush()
        while True:
            message = self.read()
            if message.get("id") == self.number and "ok" in message:
                return message
            self.events.append(message)

    def until(self, name):
        while True:
            found = next((e for e in self.events if e.get("event") == name), None)
            if found:
                return found
            self.events.append(self.read())

    def close(self):
        self.process.stdin.close()
        self.process.wait(timeout=30)
        self.process.stdout.close()
        self.timer.cancel()


@unittest.skipUnless(BINARY.is_file() and subprocess.run(["which", "bwrap"], capture_output=True).returncode == 0,
                     "needs the release build and Bubblewrap")
class NativeService(unittest.TestCase):
    maxDiff = None

    def session(self, native, script):
        base = Path(self.enterContext(guarded(".velocity-service-")))
        repo, lib = base / "repo", base / "lib"
        git = {"PATH": os.environ["PATH"], "HOME": str(base), "GIT_CONFIG_GLOBAL": os.devnull,
               "GIT_AUTHOR_DATE": "2026-01-01T00:00:00+00:00", "GIT_COMMITTER_DATE": "2026-01-01T00:00:00+00:00"}
        for directory, name in ((repo, "a.py"), (lib, "value.py")):
            directory.mkdir()
            (directory / name).write_text("VALUE = 1\n")
            for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "base"]):
                subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=directory,
                               env=git, check=True)
        (base / "mock.json").write_text(json.dumps(MOCK))
        env = {"PATH": os.environ["PATH"], "HOME": str(base), "LANG": "C.UTF-8", "AUTOROUTER_CONTEXT": "0",
               "AUTOROUTER_HOME": str(base / "state"), "XDG_STATE_HOME": str(base / "xdg"),
               "AUTOROUTER_RELEASE": str(ROOT), "PYTHONPATH": str(ROOT / "src"), "AUTOROUTER_NATIVE_FUSION": "0"}
        if native:
            del env["AUTOROUTER_NATIVE_FUSION"]
        command = ([str(BINARY), "fusion-service"] if native
                   else [sys.executable, "-m", "autorouter.fusion_service"])
        client = Client(command, repo, env)
        try:
            record = script(client, base)
        finally:
            client.close()
        return self.normalize(record, base)

    def normalize(self, record, base):
        names = {}

        def text(value):
            value = value.replace(str(base), "<base>")
            value = re.sub(r"\b[0-9a-f]{64}\b", "<sha256>", value)
            for size, kind in ((40, "commit"), (24, "task"), (12, "short"), (7, "head")):
                value = re.sub(rf"\b[0-9a-f]{{{size}}}\b",
                               lambda m: names.setdefault(m[0], f"<{kind}{len(names)}>"), value)
            return re.sub(r"\b\d+\.\d+s\b", "<time>", value)

        def walk(value):
            if isinstance(value, dict):
                return {text(k): "<volatile>" if k in VOLATILE and v is not None else walk(v)
                        for k, v in sorted(value.items()) if k != "context"}
            if isinstance(value, list):
                return [walk(v) for v in value]
            return text(value) if isinstance(value, str) else value

        return walk(record)

    def both(self, script):
        python, native = self.session(False, script), self.session(True, script)
        self.assertEqual(sorted(python), sorted(native))
        for step in python:
            self.assertEqual(python[step], native[step], step)
        return native

    def test_questions_history_workspace_and_refusals(self):
        def script(client, base):
            record = {op: client.call(op) for op in ("hello", "history", "workspace", "assignments", "working-diff")}
            record["ask status"] = client.call("ask", prompt="status")
            record["ask work"] = client.call("ask", prompt="Fix the value")
            record["ask secret"] = client.call("ask", prompt="password = hunter2hunter2hunter2")
            record["question"] = client.call("run", prompt="what were the results?")
            record["question event"] = client.until("task-result")
            record["empty"] = client.call("run", prompt="  ")
            record["unknown"] = client.call("nonsense")
            record["no task"] = client.call("task", task="0" * 24)
            record["add"] = client.call("workspace", action="add-repo", name="lib", values=[str(base / "lib")])
            record["verify"] = client.call("workspace", action="verify", name="lib", values=["true"])
            record["dirty"] = client.call("workspace", action="dirty", values=["snapshot"])
            record["bad dirty"] = client.call("workspace", action="dirty", values=["x"])
            record["unregistered"] = client.call("workspace", action="verify", name="other", values=["true"])
            record["remove"] = client.call("workspace", action="remove-repo", name="lib")
            record["connect openai"] = client.call("connect", provider="openai")
            record["connect other"] = client.call("connect", provider="nobody")
            record["connect anthropic"] = client.call("connect", provider="anthropic", action="disconnect")
            record["local"] = client.call("local")
            record["configure"] = client.call("local", action="configure", context=4096, port=1)
            record["configure bad"] = client.call("local", action="configure", context=0)
            record["memory"] = client.call("memory", query="value")
            client.events.clear()
            record["providers"] = client.call("providers", names=["mock"])
            while not any(e.get("status", {}).get("connection", "probing") != "probing" for e in client.events):
                client.events.append(client.read())
            record["probed"] = client.events[-1]
            return record
        self.both(script)

    def test_a_task_streams_and_leaves_the_same_history(self):
        def script(client, base):
            record = {"run": client.call("run", prompt="Fix the value", provider="mock", agent="on",
                                         mock=str(base / "mock.json"), files=["a.py"], verify=[CHECK])}
            result = client.until("task-result")
            record["result"] = result
            events = [e for e in client.events if e.get("event") == "task"]
            record["kinds"] = [e["kind"] for e in events]
            record["last snapshot"] = events[-1]["task"]
            record["stream"] = [(e["node"], e["stream"], e["text"]) for e in client.events
                                if e.get("event") == "stream"]
            task = result["result"]["id"]
            record["history"] = client.call("history")
            detail = client.call("task", task=task)
            detail["data"]["events"] = [e["kind"] for e in detail["data"]["events"] if e["kind"] != "admitted"]
            record["task"] = detail
            record["diff"] = client.call("diff", task=task)
            record["logs"] = client.call("logs", task=task)
            record["control"] = client.call("control", task=task)
            record["assign done"] = client.call("assign", task=task, node="implement")
            record["publication"] = client.call("publication", task=task)
            record["recover"] = client.call("publication", task=task, action="recover")
            record["rollback"] = client.call("publication", task=task, action="rollback")
            record["after rollback"] = client.call("diff", task=task)
            return record
        record = self.both(script)
        self.assertEqual("verified", record["result"]["result"]["status"], record["result"])


if __name__ == "__main__":
    unittest.main()
