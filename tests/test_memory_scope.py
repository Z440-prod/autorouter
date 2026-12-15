"""The shared memory MCP servers never return another project's notes."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("AUTOROUTER_TEST_BINARY") or ROOT / "runtime/target/release/autorouter-runtime")


class MemoryScope(unittest.TestCase):
    def test_python_server(self):
        self.check([sys.executable, "-m", "autorouter.mcp"])

    @unittest.skipUnless(BINARY.is_file(), "needs the release build")
    def test_native_server(self):
        self.check([str(BINARY), "memory-mcp"])

    def check(self, command):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            env = {"PATH": os.environ["PATH"], "HOME": str(base), "AUTOROUTER_HOME": str(base / "state"),
                   "AUTOROUTER_CONFIG": str(base / "config" / "autorouter" / "config.json"), "PYTHONPATH": str(ROOT / "src"),
                   "GIT_CONFIG_GLOBAL": os.devnull}
            ids = {}
            for name in ("alpha", "beta"):
                repo = base / name
                repo.mkdir()
                (repo / "f").write_text(name)
                for args in (["init", "-q"], ["add", "f"],
                             ["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-qm", name]):
                    subprocess.run(["git", "-C", str(repo), *args], env=env, check=True)
                ids[name] = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], env=env, text=True).strip()
            vault = base / "vault"
            vault.mkdir()
            foreign = {
                "plain": f"---\nproject: {ids['alpha']}\n---\n",
                "bom": f"﻿---\nproject: {ids['alpha']}\n---\n",
                "dashes": f"---\ntitle: a --- b\nproject: {ids['alpha']}\n---\n",
                "short": f"---\ngit_revision: {ids['alpha'][:12]}\n---\n",
            }
            foreign["spaced"] = f"--- \nproject : {ids['alpha']}\n...\n"
            foreign["comment"] = f"---\ngit_revision: {ids['alpha']} # pinned\n---\n"
            foreign["quoted"] = f"---\n\"project\": {ids['alpha']}\n---\n"
            foreign["tabbed"] = f"---\ngit_revision: {ids['alpha']}\t# pinned\n---\n"
            foreign["six"] = f"---\ngit_revision: {ids['alpha'][:6]}\n---\n"
            # More foreign notes than the result limit, so filtering after the limit would hide the local one.
            for i in range(240):
                foreign[f"crowd{i}"] = foreign["plain"]
            for name, head in foreign.items():
                (vault / f"{name}.md").write_text(head + "zebra zebra zebra\n")
            (vault / "own.md").write_text(f"---\nproject: {ids['beta']}\n---\nzebra once among other words\n")
            config = base / "config" / "autorouter"
            config.mkdir(parents=True)
            (config / "config.json").write_text(json.dumps({"vault": str(vault)}))
            request = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                  "params": {"name": "memory_search", "arguments": {"query": "zebra"}}})
            for name, expected in (("beta", {"own.md"}), ("alpha", None), ("beta", {"own.md"})):
                # An inherited GIT_DIR must not make one checkout pass for another.
                if name == "alpha":
                    # A header stored wrongly by an older binary sharing the index is not trusted.
                    with sqlite3.connect(next(base.glob("state/*.sqlite"))) as db:
                        db.execute("UPDATE notes SET metadata=?", (json.dumps({"tags": [], "frontmatter": ""}),))
                extra = {"GIT_DIR": str(base / "alpha" / ".git")} if name == "beta" else {}
                r = subprocess.run(command, input=request + "\n", cwd=base / name, env={**env, **extra},
                                   capture_output=True, text=True, timeout=60)
                reply = json.loads(r.stdout.splitlines()[0])
                paths = {m["path"] for m in json.loads(reply["result"]["content"][0]["text"])}
                if expected:
                    self.assertEqual(paths, expected, r.stderr)
                else:
                    self.assertTrue(paths and "own.md" not in paths, paths)


if __name__ == "__main__":
    unittest.main()
