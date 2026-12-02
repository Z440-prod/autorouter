#!/usr/bin/env python3
"""Prepare ONE small native Claude Code handoff. Nothing here calls Claude or any model.

Creates a tiny git repository, plans one task offline (no inference), and assigns its single node to the native
Claude session. You then start Claude Code in that directory yourself and run /fusion-task.

  python3 scripts/prepare-native-handoff.py [DIR]       # default ~/fusion-native-handoff
"""
import json, os, subprocess, sys, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CODE = {"slug.py": "def slug(text):\n    return text.lower().replace(' ', '_')\n",
        "test_slug.py": "import unittest\nfrom slug import slug\n\nclass T(unittest.TestCase):\n    def test(self):\n"
                        "        self.assertEqual(slug('Hello World'), 'hello-world')\n        self.assertEqual(slug(' a  b '), 'a-b')\n"}


def main(target):
    repo = Path(target).expanduser(); repo.mkdir(parents=True, exist_ok=True)
    sh = lambda *a, **k: subprocess.run(a, cwd=repo, check=True, capture_output=True, text=True, **k)
    if not (repo / ".git").exists():
        sh("git", "init", "-q", "-b", "main"); sh("git", "config", "user.email", "native-demo@example.invalid"); sh("git", "config", "user.name", "Native demo")
    for name, text in CODE.items():
        (repo / name).write_text(text)
    sh("git", "add", "."); sh("git", "commit", "-qm", "native handoff demo base", "--allow-empty")
    env = {**os.environ, "PYTHONPATH": str(ROOT / "src")}
    with tempfile.TemporaryDirectory() as tmp:
        graph = Path(tmp) / "plan.json"; fixture = Path(tmp) / "fixture.json"
        graph.write_text(json.dumps({"tasks": [{"id": "fix", "objective": "slug() must join words with single hyphens, lower-case, and ignore surrounding whitespace",
                                                "files": ["slug.py"], "depends_on": []}]}))
        fixture.write_text("{}")
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--plan-only", "--quiet", "--provider", "mock", "--mock", str(fixture),
                              "--graph", str(graph), "--file", "slug.py", "--verify", "python3 -m unittest -q",
                              "Fix slug() so the unit tests in test_slug.py pass"], capture_output=True, text=True, cwd=repo, env=env, check=True)
    task = json.loads(out.stdout)["id"]
    code = ("import json,sys;from autorouter.fusion_cli import directory_store;from autorouter.fusion_git import repository;"
            "from autorouter.fusion_mcp import Assignments;"
            f"s=directory_store(repository());print(json.dumps(Assignments(s).assign(s.get('{task}'),'fix','anthropic'),default=str)[:300])")
    res = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, cwd=repo, env=env)
    if res.returncode:
        sys.exit("assignment failed: " + res.stderr.strip()[-400:])
    print(f"""Prepared native handoff in {repo}
  task {task}, node 'fix' assigned to the native Claude session (nothing claimed, no model called)

Do this yourself (it uses your Claude subscription, only when you decide):
  1. cd {repo}
  2. claude                      # a NEW session; MCP servers load at session start
  3. /fusion-task {task}/fix
  Claude claims the node, reads the committed file, submits a whole-file write to slug.py, asks Fusion to verify
  in the sandbox, and reports the verifier's exact result. To watch it live: in AutoRouter run `autorouter` in
  that directory, then /plan and /resume {task}.
Manual fallback (no MCP): `autorouter fusion handoff anthropic {task} --node fix --out packet.txt` writes the
  self-contained prompt; save Claude's JSON reply and import it with
  `autorouter fusion handoff anthropic {task} --node fix --result reply.json`
Verification and import never trust the model's own claim of success.""")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "~/fusion-native-handoff")
