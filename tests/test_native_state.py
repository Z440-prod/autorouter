"""The Rust task reader must report exactly what the Python orchestrator reports."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from autorouter import fusion_cli
from autorouter.universal import workspace_dir

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(os.environ.get("AUTOROUTER_TEST_RUNTIME")
              or ROOT / "runtime/target/release/autorouter-runtime")


def attempt(provider="mock", role="implementation", status="accepted", **extra):
    return {"provider": provider, "role": role, "status": status, "reserved_tokens": 900,
            "handoff_bytes": 2, "model": "m", "effort": None, "node": "work", "generation": 1, **extra}


def state(number, status="paused", **extra):
    return {"id": f"{number:024x}", "status": status, "orchestration": 2, "harness": "6.2.0rc4",
            "objective": "Fix café", "strategy": "single", "base": "b" * 40, "mode": "auto",
            "limits": {"tokens": 40_000, "calls": 4, "seconds": 600, "context_bytes": 48_000},
            "attempts": [], "nodes": {}, "knowledge": ["secret-free"], "graph": None,
            "task_profile": {"labels": [], "difficulty": "low"}, **extra}


def cases():
    spent = attempt(usage={"input": 30_000, "output": 5, "cached": 7}, dispatched=True, seconds=1.2345)
    many = [attempt(dispatched=True, status="failed", limited=True, seconds=0.1) for _ in range(4)]
    errors = ["Task and selected evidence exceed the context budget", "Missing toolchain: cargo",
              "Waiting for your Claude Code session", "Repository HEAD changed during the task",
              "Anything else"]
    items = [state(n, error=error) for n, error in enumerate(errors)]
    items += [
        state(10, error="Task budget exhausted", attempts=[spent]),
        state(11, error="Task budget exhausted", attempts=many),
        state(12, "failed", error="phase budget exhausted", wall_seconds=601),
        state(13, "verified", attempts=[spent, attempt("openai", "plan", handoff_bytes=80),
                                        attempt("local", "review", usage={"input": 3}, dispatched=False)],
              review={"status": "advisory"}),
        state(14, "superseded", superseded_by="f" * 24),
        state(15, orchestration=1, strategy="single", files=[]),
        state(16, orchestration=1, strategy="agentic", objective="Explain it. Do not modify any files."),
        state(17, orchestration=1, strategy="agentic", objective="Change the files"),
        state(18, "reported", strategy="diagnostic", local_note="explained a failing command"),
        state(19, "planned", nodes={"z": {"kind": "claude", "status": "pending"},
                                    "a": {"kind": "claude", "status": "done"}}),
        state(20, task_profile={"assist": {"classify": "local model added python"}},
              attempts=[attempt("anthropic-native", "code-review")], error=None),
    ]
    return items


@unittest.skipUnless(BINARY.is_file(), "build the runtime first: cargo build --release")
class NativeStatus(unittest.TestCase):
    maxDiff = None

    def test_reports_match_python(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve() / "repo"
            root.mkdir()
            subprocess.run(["git", "init", "-q", root], check=True)
            env = {"AUTOROUTER_HOME": str(Path(temp) / "home"), "AUTOROUTER_RELEASE": str(ROOT)}
            with patch.dict(os.environ, env):
                store = fusion_cli.directory_store(root)
                for item in cases():
                    store.save(item, "started", {})
                expected = [fusion_cli.report(store.get(item["id"])) for item in cases()]
                store.db.close()
                marker = workspace_dir(root) / "fusion/root"
                marker.unlink()

                def native(*args):
                    done = subprocess.run([BINARY, *args], cwd=root, capture_output=True, text=True,
                                          timeout=20)
                    return done.returncode, done.stdout, done.stderr

                for item, wanted in zip(cases(), expected):
                    with self.subTest(item["id"]):
                        code, out, err = native("status", item["id"])
                        self.assertEqual((code, err), (0, ""))
                        self.assertEqual(json.loads(out), wanted)
                self.assertEqual(marker.read_bytes(), os.fsencode(root))
                history = json.loads(native("fusion-history")[1])
                self.assertEqual(history, expected[::-1][:20])
                code, _, err = native("status", "f" * 24)
                self.assertEqual((code, err), (1, "AutoRouter Fusion: Unknown task\n"))


if __name__ == "__main__":
    unittest.main()
