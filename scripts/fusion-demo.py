#!/usr/bin/env python3
"""Create an offline demo repository, task graph and provider fixture for the Fusion TUI. No inference."""
import json, subprocess, sys
from pathlib import Path

def main(target):
    root = Path(target); root.mkdir(parents=True, exist_ok=True)
    repo = root / "repo"; repo.mkdir(exist_ok=True)
    sh = lambda *a: subprocess.run(a, cwd=repo, check=True, capture_output=True)
    if not (repo / ".git").exists():
        sh("git", "init", "-q", "-b", "main")
        sh("git", "config", "user.email", "demo@example.invalid"); sh("git", "config", "user.name", "Demo")
    (repo / "a.py").write_text("VALUE = 1\n"); (repo / "b.py").write_text("VALUE = 2\n")
    (repo / "test_values.py").write_text("import unittest, a, b\nclass Check(unittest.TestCase):\n"
        "    def test_values(self): self.assertEqual((a.VALUE,b.VALUE),(10,20))\n")
    sh("git", "add", "."); sh("git", "commit", "-qm", "demo base", "--allow-empty")
    node = lambda n, f, d=(): {"id": n, "objective": f"Set VALUE in {f[0]} so the tests pass", "files": f, "depends_on": list(d)}
    plan = {"tasks": [node("a", ["a.py"]), node("b", ["b.py"]), ]}
    proposal = lambda path, text: {"summary": f"Set {path} to its expected value", "edits": [{"path": path, "action": "write", "text": text}],
        "findings": [], "evidence": [], "blockers": [], "next_action": "Verify the changes.", "help_request": {"objective": "", "files": []}}
    (root / "plan.json").write_text(json.dumps(plan))
    (root / "fixture.json").write_text(json.dumps({"a": proposal("a.py", "VALUE = 10\n"), "b": proposal("b.py", "VALUE = 20\n")}))
    print(repo)

if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "/tmp/fusion-demo")
