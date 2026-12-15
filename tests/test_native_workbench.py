"""Differential tool contract: the Python workbench and the Rust one answer identical call sequences
on identical repositories with identical text, candidate overlay, receipts and artifacts."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import unittest
from unittest import mock

import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fixture_guard import guarded  # noqa: E402

from autorouter.fusion_agent import Workbench
from autorouter.fusion_git import Project

RUNTIME = os.environ.get("AUTOROUTER_ROUTE_BINARY") or str(
    Path(__file__).resolve().parents[1] / "runtime/target/debug/autorouter-runtime")
# Built at run time so that this file itself holds nothing that looks like a credential.
FAKE = "api_" + 'key = "' + "x" * 20 + '"'
PARTIAL = "[PARTIAL: 5 of 9 characters omitted here]"


def git(root, *args):
    environment = {**os.environ, "GIT_AUTHOR_DATE": "2026-01-02T03:04:05Z", "GIT_COMMITTER_DATE": "2026-01-02T03:04:05Z",
                   "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_NAME": "t",
                   "GIT_COMMITTER_EMAIL": "t@example.invalid"}
    return subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True, env=environment).stdout


def repository(root, files, links=()):
    root.mkdir(parents=True)
    git(root, "init", "-q", "-b", "main")
    for path, content in files.items():
        target = root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content if isinstance(content, bytes) else content.encode())
    for name, destination in links:
        (root / name).symlink_to(destination)
    git(root, "add", "-A", "-f")
    git(root, "commit", "-qm", "base")
    (root / "src/app.py").write_text(files["src/app.py"] + "\n\ndef extra():\n    return 2\n")
    git(root, "commit", "-aqm", "add extra\n\nbody line")
    return git(root, "rev-parse", "HEAD").decode().strip()


FILES = {
    "README.md": "# Demo\n\nUsage notes.\n",
    "docs/a/deep.txt": "deep\n",
    "src/app.py": "from src import util\n\n\nclass App:\n    def run(self):\n        return util.helper()\n",
    "src/util.py": "def helper():\n    return 1\n",
    "src/__init__.py": "",
    "src/long.py": "# " + "needle " * 60 + "\n" + "".join(f"value_{i} = {i}\n" for i in range(900)),
    "src/big.py": "# filler\n" * 60_000,
    "src/wide.py": "x = '" + "w" * 9_000 + "'\ny = 2\n",
    "tests/test_app.py": "import unittest\n\nfrom src.app import App\n\n\nclass T(unittest.TestCase):\n"
                         "    def test_run(self):\n        self.assertEqual(App().run(), 1)\n",
    "conftest.py": "",
    "data.bin": b"needle\x00\x01",
    "settings.py": "name = 'demo'\n" + FAKE + "\n",
    ".env": "needle=1\n",
    ".gitignore": "build/\n",
    "scripts/tool.sh": "#!/bin/sh\necho needle\n",
}
LINKS = (("inside", "src/util.py"), ("outside", "../../etc/hostname"))


def calls(*items):
    return [{"tool": tool, "args": args} for tool, args in items]


READING = calls(
    ("list_files", {}), ("list_files", {"prefix": "src/"}), ("list_files", {"repo": "other"}),
    ("list_files", {"repo": "nope"}), ("list_files", {"extra": 1}),
    ("search", {"query": "needle"}), ("search", {"query": "HELPER|class "}), ("search", {"query": " | "}),
    ("search", {"query": "absent-everywhere"}), ("search", {"query": "value_", "prefix": "src"}), ("search", {}),
    ("read_file", {"path": "src/util.py"}), ("read_file", {"path": "src/util.py"}),
    ("read_file", {"path": "src/util.py"}), ("read_file", {"path": "src/long.py", "start": 3, "lines": 5}),
    ("read_file", {"path": "src/long.py", "lines": 5000}), ("read_file", {"path": "src/wide.py"}),
    ("read_file", {"path": "src/big.py"}), ("read_file", {"path": "data.bin"}), ("read_file", {"path": "settings.py"}),
    ("read_file", {"path": ".env"}), ("read_file", {"path": "../x"}), ("read_file", {"path": "missing.py"}),
    ("read_file", {"path": "inside"}), ("read_file", {}),
    ("find_symbol", {"name": "helper"}), ("find_symbol", {"name": "value_"}), ("find_symbol", {"name": "zzz"}),
    ("git_history", {}), ("git_history", {"path": "src/app.py"}), ("git_history", {"path": "never.py"}),
    ("git_history", {"commit": "nothex"}), ("git_history", {"commit": "HEAD"}),
    ("read_output", {"id": "0" * 64}), ("read_output", {"id": "../../x"}),
    ("shell", {"command": "ls"}),
)
WRITING = calls(
    ("write_file", {"path": "src/util.py", "content": "def helper():\n    return 1\n"}),
    ("write_file", {"path": "src/util.py", "content": "def helper():\n    return 3\n"}),
    ("write_file", {"path": "src/new.py", "content": "é = 1\n"}),
    ("write_file", {"path": "tests/test_new.py", "content": "pass\n"}),
    ("write_file", {"path": "tests/test_app.py", "content": "pass\n"}),
    ("write_file", {"path": "conftest.py", "content": "pass\n"}),
    ("write_file", {"path": "src/pkg/__init__.py", "content": ""}),
    ("write_file", {"path": "guarded/x.py", "content": "pass\n"}),
    ("write_file", {"path": "json.py", "content": "pass\n"}),
    ("write_file", {"path": "pytest/a.py", "content": "pass\n"}),
    ("write_file", {"path": ".git/config", "content": "pass\n"}),
    ("write_file", {"path": "../escape.py", "content": "pass\n"}),
    ("write_file", {"path": "inside", "content": "pass\n"}),
    ("write_file", {"path": "inside/child", "content": "pass\n"}),
    ("write_file", {"path": ".env", "content": "pass\n"}),
    ("write_file", {"path": "leak.py", "content": FAKE}),
    ("write_file", {"path": "cut.py", "content": PARTIAL}),
    ("write_file", {"path": "nul.py", "content": "a\x00b"}),
    ("replace_in_file", {"path": "src/app.py", "old": "return 2", "new": "return 4"}),
    ("replace_in_file", {"path": "src/app.py", "old": "return", "new": "yield"}),
    ("replace_in_file", {"path": "src/app.py", "old": "", "new": "x"}),
    ("delete_file", {"path": "docs/a/deep.txt"}), ("delete_file", {"path": "docs/a/deep.txt"}),
    ("delete_file", {"path": "src/new.py"}), ("delete_file", {"path": "missing.py"}),
    ("read_file", {"path": "src/util.py"}), ("search", {"query": "return 3"}), ("list_files", {}),
)
COMMANDS = calls(
    ("run_command", {"argv": ["python3", "-m", "unittest", "discover", "-s", "tests"]}),
    ("write_file", {"path": "src/util.py", "content": "def helper():\n    return 2\n"}),
    ("run_command", {"argv": ["python3", "-m", "unittest", "discover", "-s", "tests"]}),
    # Credentials and the user's checkout are not there; the network is gone; writes are discarded.
    ("run_command", {"argv": ["python3", "-c",
                              "import os,socket\nprint(sorted(os.listdir('.')), os.environ.get('HOME'))\n"
                              "print(os.path.exists('/home'), os.path.exists('.env'), os.path.exists('settings.py'))\n"
                              "open('made','w').write('x')\nsocket.create_connection(('1.1.1.1',53),1)"]}),
    ("run_command", {"argv": ["ls", "made"]}),
    ("run_command", {"argv": ["cat", "/repos/other/o.py"], "repo": "main"}),
    ("run_command", {"argv": ["git", "log", "--oneline"]}),
    ("run_command", {"argv": ["sleep", "5"], "timeout": 1}),
    ("run_command", {"argv": ["no-such-program"]}), ("run_command", {"argv": ["/bin/sh"]}),
    ("run_command", {"argv": []}), ("run_command", {"argv": ["x" * 5000]}),
    ("run_command", {"argv": ["python3", "-c", "print('line of output\\n' * 4000 + 'Error: late failure')"]}),
)


@unittest.skipUnless(Path(RUNTIME).is_file() and shutil.which("bwrap"), "needs the built runtime and Bubblewrap")
class NativeWorkbench(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(guarded(".velocity-workbench-")))  # the sandbox hides /tmp contents
        home = mock.patch.dict(os.environ, {"AUTOROUTER_HOME": str(self.folder / "home")})
        home.start()
        self.addCleanup(home.stop)
        self.repos = {}
        for name, files, links in (("main", FILES, LINKS),
                                   ("other", {"o.py": "needle = 1\n", "src/app.py": "pass\n"}, ())):
            path = self.folder / "repos" / name
            self.repos[name] = {"name": name, "path": str(path), "base": repository(path, files, links)}

    def python(self, sequence, directory, **options):
        repos = {name: Project(Path(item["path"]), item["base"]) for name, item in self.repos.items()}
        bench = Workbench(repos, directory, writable=options.get("writable", ()), rules=options.get("rules", ()),
                          max_calls=options.get("maxCalls", 150))
        bench.read_only = options.get("readOnly", False)
        bench.max_files = options.get("maxFiles", 60)
        bench.output_limit = options.get("outputLimit", 8000)
        results = []
        for call in sequence:
            bench.exhausted = lambda: call.get("exhausted", False)
            bench.pressure = lambda: 0.9 if call.get("pressure") else 0.0
            results.append(list(bench.call(call["tool"], call["args"])))
        return {"specs": bench.specs, "results": results, "overlay": bench.overlay, "changed": bench.changed(),
                "orientation": bench.orientation(), "small": bench.small_sources(),
                "withheld": sorted(bench.withheld)}

    def rust(self, sequence, directory, **options):
        request = {"repos": list(self.repos.values()), "directory": str(directory),
                   "stateRoot": str(self.folder / "home"), "calls": sequence, **options}
        done = subprocess.run([RUNTIME, "fusion-tools"], input=json.dumps(request).encode(), capture_output=True,
                              timeout=300)
        self.assertEqual(0, done.returncode, done.stderr.decode())
        return json.loads(done.stdout)

    def compare(self, sequence, timed=False, **options):
        found = {}
        for name in ("python", "rust"):
            directory = self.folder / name / hashlib.sha256(json.dumps(sequence).encode()).hexdigest()[:8]
            directory.mkdir(parents=True)
            data = getattr(self, name)(sequence, directory, **options)
            data["results"] = [[ok, re.sub(r"\bin \d+(\.\d+)?s\b|\d+\.\d+s\b", "TIME", text)]
                               for ok, text in data["results"]]
            log = directory / "agent-tools.jsonl"
            data["receipts"] = [json.loads(line) for line in log.read_text().splitlines()] if log.is_file() else []
            data["artifacts"] = sorted(p.name for p in directory.glob("artifacts/*"))
            if timed:  # a stored command transcript starts with its duration, so only its hash may differ
                data["results"] = [[ok, re.sub(r"\b[0-9a-f]{64}\b", "HASH", text)] for ok, text in data["results"]]
                # The duration's width moves the clip boundary and the totals by a character or so.
                for result in data["results"]:
                    text = re.sub(r"\n[^\n]*\n(?=\[PARTIAL:)", "\n", result[1])
                    result[1] = re.sub(r"\d+(?= of \d+ characters)|(?<= of )\d+(?= characters)|"
                                       r"(?<=original )\d+(?= bytes)", "N", text)
                data["artifacts"] = len(data["artifacts"])
                for receipt in data["receipts"]:
                    if receipt["tool"] == "run_command":
                        del receipt["chars"]
            saved = directory / "agent-overlay.json"
            data["saved"] = json.loads(saved.read_text()) if saved.is_file() else None
            found[name] = data
        python, rust = found["python"], found["rust"]
        for index, (call, a, b) in enumerate(zip(sequence, python["results"], rust["results"])):
            self.assertEqual(a, b, f"call {index}: {call['tool']} {json.dumps(call['args'])[:200]}")
        for key in python:
            self.assertEqual(python[key], rust[key], key)
        return python

    def outcomes(self, data):
        return [ok for ok, _ in data["results"]]

    def test_reading_tools(self):
        data = self.compare(READING)
        texts = [text for _, text in data["results"]]
        # Guard against comparing two identical failures where a behaviour was meant to run.
        self.assertIn("src/app.py", texts[0])
        self.assertTrue(any("[unchanged since your earlier read" in t for t in texts))
        self.assertTrue(any("imported by: " in t for t in texts))
        self.assertTrue(any("PARTIAL line" in t for t in texts))
        self.assertTrue(any("[not searched: 1 binary files" in t for t in texts))
        self.assertGreater(sum(self.outcomes(data)), 15)

    def test_writing_tools_and_permissions(self):
        data = self.compare(WRITING, rules=["guarded"])
        refused = " ".join(text for ok, text in data["results"] if not ok)
        for reason in ("protected by the acceptance criteria", "would shadow a module", "credential-like",
                       "PARTIAL notice", "must occur exactly once", "does not exist"):
            self.assertIn(reason, refused)
        self.assertEqual(data["overlay"]["main"]["docs/a/deep.txt"], None)
        self.assertNotIn("src/new.py", data["overlay"]["main"])

    def test_restrictions_and_budgets(self):
        write = ("write_file", {"path": "src/util.py", "content": "pass\n"})
        other = ("write_file", {"path": "src/app.py", "content": "pass\n", "repo": "other"})
        data = self.compare(calls(write, other), readOnly=True)
        self.assertEqual([False, False], self.outcomes(data))
        data = self.compare(calls(write, other, ("write_file", {"path": "src/app.py", "content": "pass\n"})),
                            writable=["src/util.py"])
        self.assertEqual([True, False, False], self.outcomes(data))
        data = self.compare(calls(write, ("write_file", {"path": "a.py", "content": "1\n"})), maxFiles=1)
        self.assertEqual([True, False], self.outcomes(data))
        data = self.compare(calls(*[("list_files", {})] * 3), maxCalls=2)
        self.assertIn("Tool budget exhausted", data["results"][-1][1])
        data = self.compare([{"tool": "list_files", "args": {}, "exhausted": True},
                             {"tool": "list_files", "args": {}, "pressure": True}])
        self.assertIn("over 80%", data["results"][1][1])
        data = self.compare(calls(*[("search", {"query": "helper"})] * 10))
        self.assertIn("Change approach", data["results"][4][1])
        self.assertIn("Loop detected", data["results"][-1][1])

    def test_clipped_output_stays_retrievable(self):
        long = calls(("read_file", {"path": "src/long.py"}), ("search", {"query": "value_"}))
        first = self.compare(long, outputLimit=900)
        identifier = re.search(r'read_output\(id="([0-9a-f]{64})"', first["results"][1][1]).group(1)
        # Each side reads back the artifact it wrote itself.
        data = self.compare(long + calls(("read_output", {"id": identifier, "offset": 100})), outputLimit=900)
        self.assertIn("[characters 100-", data["results"][2][1])

    def test_commands_run_in_the_same_sandbox(self):
        data = self.compare(COMMANDS, timed=True)
        texts = [text for _, text in data["results"]]
        self.assertTrue(texts[0].startswith("exit 0 "), texts[0])
        self.assertTrue(texts[2].startswith("exit 1 "), texts[2])
        self.assertIn("False False False", texts[3])
        self.assertIn("Network is unreachable", texts[3])
        self.assertIn("needle = 1", texts[5])
        self.assertIn("exit 124", texts[7])
        self.assertEqual(["main/settings.py"], data["withheld"])

    def test_mistyped_arguments_are_refused_natively(self):
        """Intentional difference: Python iterates a string argv character by character and tries to run "l"."""
        directory = self.folder / "typed"
        directory.mkdir()
        data = self.rust(calls(("run_command", {"argv": "ls"}), ("read_file", {"path": "src/util.py", "start": "2"}),
                               ("write_file", {"path": "a.py", "content": 5})), directory)
        self.assertEqual([False, False, False], self.outcomes(data))
        self.assertEqual({}, data["changed"])


if __name__ == "__main__":
    unittest.main()
