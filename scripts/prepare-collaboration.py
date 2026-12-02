#!/usr/bin/env python3
"""Codex + local Qwen + user-run Claude on one dependency graph.

Runs ONE included-use Codex turn and one local Qwen turn, then stops: the dependent node is reserved for a
native Claude Code session that only you start. Needs a connected local server (`autorouter local start`).

  python3 scripts/prepare-collaboration.py DIR --authorize
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CODE = {
    "window.py": "def window(xs, n):\n    return [xs[i:i+n] for i in range(len(xs) - n)]\n",
    "stats.py": "def mean(xs):\n    return sum(xs) // len(xs)\n",
    "report.py": "def moving_average(xs, n):\n    raise NotImplementedError\n",
    "test_report.py": "import unittest\nfrom report import moving_average\n\nclass T(unittest.TestCase):\n    def test(self):\n"
                      "        self.assertEqual(moving_average([1, 2, 3, 4], 2), [1.5, 2.5, 3.5])\n"
                      "        self.assertEqual(moving_average([1], 2), [])\n",
}
# Order matters: the first node goes to the lead (Codex), the second to the collaborator (local).
NODES = [
    {"id": "window", "objective": "window(xs, n) must return every contiguous slice of length n; it misses the last one",
     "files": ["window.py"], "depends_on": []},
    {"id": "mean", "objective": "mean(xs) must return the arithmetic mean as a float", "files": ["stats.py"], "depends_on": []},
    {"id": "report", "objective": "Implement moving_average(xs, n) using window() and mean()",
     "files": ["report.py"], "depends_on": ["window", "mean"]},
]


def main(target):
    repo = Path(target).expanduser()
    if repo.exists():
        sys.exit(f"{repo} already exists; choose a new directory")
    repo.mkdir(parents=True)
    for name, text in CODE.items():
        (repo / name).write_text(text)
    for argv in (["init", "-q", "-b", "main"], ["add", "."],
                 ["-c", "user.name=Collab demo", "-c", "user.email=collab@example.invalid", "commit", "-qm", "base"]):
        subprocess.run(["git", *argv], cwd=repo, check=True)
    env = {**os.environ, "PYTHONPATH": str(ROOT / "src")}

    def fusion(*args):
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--quiet", *args],
                             capture_output=True, text=True, cwd=repo, env=env)
        try:
            return json.loads(out.stdout)
        except ValueError:
            sys.exit("Fusion failed: " + out.stderr.strip()[-400:])

    with tempfile.TemporaryDirectory() as tmp:
        graph = Path(tmp) / "plan.json"
        graph.write_text(json.dumps({"tasks": NODES}))
        task = fusion("--plan-only", "--provider", "openai", "--collaborate-with", "local", "--graph", str(graph),
                      "--file", "window.py", "--file", "stats.py", "--file", "report.py", "--review", "off",
                      "--no-local-assist", "--max-calls", "2", "--verify", "python3 -m unittest -q",
                      "Make moving_average pass test_report.py")["id"]
    code = ("from autorouter.fusion_cli import directory_store;from autorouter.fusion_git import repository;"
            "from autorouter.fusion_mcp import Assignments;s=directory_store(repository());"
            f"Assignments(s).assign(s.get('{task}'),'report')")
    subprocess.run([sys.executable, "-c", code], cwd=repo, env=env, check=True)
    state = fusion("--resume", task)
    summary = {"task": task, "status": state["status"], "waiting": state.get("error"),
               "nodes": {k: [v["status"], v.get("provider")] for k, v in state["nodes"].items()},
               "usage": state.get("usage"), "wall_seconds": state.get("wall_seconds")}
    print(json.dumps(summary, indent=1))
    print(f"\nNext, only if you choose to spend Claude usage:  cd {repo} && claude   then   /fusion-task {task}/report")


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[2] != "--authorize":
        sys.exit(__doc__)
    main(sys.argv[1])
