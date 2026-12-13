"""The Rust memory MCP server must answer exactly like the Python one it replaces."""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest

REPO = Path(__file__).resolve().parents[1]
BINARY = REPO / "runtime/target/release/autorouter-runtime"


def call(name, **arguments):
    return {"method": "tools/call", "params": {"name": name, "arguments": arguments}}


REQUESTS = [
    {"method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
    {"method": "ping"},
    {"method": "tools/list"},
    call("memory_search", query="routing escalation"),
    call("memory_search", query="routing", folder="Architecture"),
    call("memory_search", query="router.rs"),
    call("memory_search", query='quote " injection OR NEAR('),
    call("memory_search", query="PRIVATEMARKER"),
    call("memory_search", query="routing", folder="../outside"),
    call("memory_search_batch", queries=["daemon", "daemon", "routing"]),
    call("memory_search_batch", queries=[]),
    call("memory_search", query="x" * 501),
    call("knowledge_search", query="graph_identity"),
    call("knowledge_search", query="nothing matches this", project="native"),
    call("knowledge_search", query="routing", project="elsewhere"),
    call("memory_status"),
    call("no_such_tool"),
    {"method": "resources/list"},
]


@unittest.skipUnless(BINARY.is_file(), "build the runtime first")
class NativeMemoryParity(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.vault = self.root / "vault"
        notes = {
            "Architecture/Routing.md": "---\nkind: decision\n---\n# Routing\nEscalation uses [[Daemon|the daemon]] #router\n",
            "Daemon.md": "# Daemon\r\nThe daemon keeps sessions. Routing stays local.\r\n",
            "notes/router.rs.md": "router.rs holds the routing policy",
            "Secret.md": "password: PRIVATEMARKER routing\n",
            "credentials/Hidden.md": "PRIVATEMARKER routing",
            ".obsidian/x.md": "PRIVATEMARKER routing",
            "passwords.md": "PRIVATEMARKER routing",
        }
        for name, text in notes.items():
            path = self.vault / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode())
        outside = self.root / "outside.md"
        outside.write_text("PRIVATEMARKER routing")
        (self.vault / "Link.md").symlink_to(outside)
        (self.vault / "linkdir").symlink_to(self.vault / "credentials")

    def graph(self, state):
        directory = state / "graphs/autorouter"
        directory.mkdir(parents=True)
        source = REPO / "src/autorouter/graph.py"
        graph = {"nodes": [{"id": 1, "label": "graph_identity()", "source_file": "src/autorouter/graph.py",
                            "source_location": "L1"},
                           {"id": 2, "label": "read_json()", "source_file": "src/autorouter/graph.py",
                            "source_location": "L2"}],
                 "links": [{"source": 1, "target": 2, "relation": "calls",
                            "source_file": "src/autorouter/graph.py", "source_location": "L3"}]}
        (directory / "graph.json").write_text(json.dumps(graph))
        (directory / "manifest.json").write_text(json.dumps({"src/autorouter/graph.py": {
            "mtime": source.stat().st_mtime,
            "sha256": hashlib.sha256(source.read_bytes()).hexdigest()}}))
        info = (directory / "graph.json").stat()
        (directory / ".graphify_build_state.json").write_text(
            json.dumps({"graph_size": info.st_size, "graph_mtime_ns": info.st_mtime_ns}))
        (directory / ".graphify_root").write_text(str(REPO))

    def ask(self, command, state, requests=REQUESTS):
        config = self.root / "config.json"
        config.write_text(json.dumps({"vault": str(self.vault)}))
        env = dict(os.environ, AUTOROUTER_HOME=str(state), AUTOROUTER_CONFIG=str(config),
                   AUTOROUTER_RELEASE=str(REPO), PYTHONPATH=str(REPO / "src"))
        lines = "".join(json.dumps({"jsonrpc": "2.0", "id": i, **r}) + "\n"
                        for i, r in enumerate(requests))
        lines += json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n"
        done = subprocess.run(command, input=lines, env=env, capture_output=True, text=True,
                              timeout=60, check=True)
        replies = [json.loads(line) for line in done.stdout.splitlines()]
        for reply in replies:
            content = reply.get("result", {}).get("content")
            if content:
                data = json.loads(content[0]["text"])
                for row in data if isinstance(data, list) else []:
                    for match in row.get("matches", [row]):
                        match["rank"] = round(match["rank"], 6)
                if isinstance(data, dict):
                    data.get("graphify", {}).pop("graph", None)  # state directories differ
                    data.get("graphify", {}).pop("indexed_at", None)
                content[0]["text"] = data
        return replies

    def test_same_answers_from_separate_indexes(self):
        answers = []
        for name, command in (("python", [sys.executable, "-m", "autorouter.mcp"]),
                              ("rust", [str(BINARY), "memory-mcp"])):
            state = self.root / name
            state.mkdir()
            self.graph(state)
            answers.append(self.ask(command, state))
        for request, python, rust in zip(REQUESTS, *answers):
            with self.subTest(request=json.dumps(request)[:120]):
                if "error" in python:
                    self.assertEqual(python["error"]["code"], rust["error"]["code"])
                else:
                    self.assertEqual(python, rust)
        self.assertEqual(len(answers[0]), len(answers[1]))
        self.assertNotIn("PRIVATEMARKER routing", json.dumps(answers[1]))
        found = answers[1][REQUESTS.index(call("knowledge_search", query="graph_identity"))]
        self.assertEqual(len(found["result"]["content"][0]["text"]["graphify"]["relationships"]), 1)

    def test_one_database_serves_both_and_tracks_changes(self):
        state = self.root / "shared"
        state.mkdir()
        python = [sys.executable, "-m", "autorouter.mcp"]
        rust = [str(BINARY), "memory-mcp"]
        search = [call("memory_search", query="daemon sessions")]

        def rows():
            with sqlite3.connect(state / "memory.sqlite") as db:
                return (db.execute("SELECT scope FROM note_snapshot").fetchone()[0],
                        db.execute("SELECT * FROM note_versions ORDER BY path").fetchall(),
                        db.execute("SELECT * FROM notes ORDER BY path").fetchall())

        self.ask(python, state, search)
        written = rows()
        self.ask(rust, state, search)
        self.assertEqual(written, rows(), "the two servers disagree about the index generation")
        (self.vault / "Daemon.md").unlink()
        (self.vault / "Fresh.md").write_text("The daemon sessions note")
        with sqlite3.connect(state / "memory.sqlite") as db:
            db.execute("UPDATE note_snapshot SET updated=0")
        paths = [r["path"] for r in self.ask(rust, state, search)[0]["result"]["content"][0]["text"]]
        self.assertIn("Fresh.md", paths)
        self.assertNotIn("Daemon.md", paths)


    def test_native_watcher_follows_edits_new_folders_and_deletions(self):
        state = self.root / "watched"
        state.mkdir()
        config = self.root / "config.json"
        config.write_text(json.dumps({"vault": str(self.vault)}))
        env = dict(os.environ, AUTOROUTER_HOME=str(state), AUTOROUTER_CONFIG=str(config))
        watcher = subprocess.Popen([str(BINARY), "memory", "watch"], env=env,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.addCleanup(watcher.stderr.close)
        self.addCleanup(watcher.wait)
        self.addCleanup(watcher.kill)

        def indexed(expected):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                try:
                    with sqlite3.connect(state / "memory.sqlite") as db:
                        paths = {r[0] for r in db.execute("SELECT path FROM notes")}
                    if expected(paths):
                        return paths
                except sqlite3.OperationalError:
                    pass
                time.sleep(.05)
            self.fail(f"watcher did not converge: {watcher.poll()}")

        indexed(lambda paths: "Daemon.md" in paths)
        (self.vault / "Added.md").write_text("added")
        indexed(lambda paths: "Added.md" in paths)
        (self.vault / "new/deeper").mkdir(parents=True)
        time.sleep(.5)
        (self.vault / "new/deeper/Nested.md").write_text("nested")
        indexed(lambda paths: "new/deeper/Nested.md" in paths)
        (self.vault / "Added.md").unlink()
        paths = indexed(lambda paths: "Added.md" not in paths)
        self.assertNotIn("Secret.md", paths)
        with sqlite3.connect(state / "memory.sqlite") as db:
            self.assertEqual(db.execute("SELECT count(*) FROM note_watcher").fetchone()[0], 1)
        self.assertIsNone(watcher.poll())


if __name__ == "__main__":
    unittest.main()
