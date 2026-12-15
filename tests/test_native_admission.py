"""`autorouter run` admitted by the Rust binary must leave the same task record, say the same things
and refuse the same requests as the Python admission it replaces. Each scenario runs once per backend
from identical repositories, and the native run must say that it did not fall back."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import re
import sqlite3
import struct
import subprocess
import sys
import termios
import threading
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fixture_guard import guarded  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(os.environ.get("AUTOROUTER_TEST_RUNTIME")
              or ROOT / "runtime/target/release/autorouter-runtime")
CHECK = "python3 -m unittest -q"
VOLATILE = {"updated", "created", "seconds", "elapsed", "wall_seconds", "reset", "recorded"}
FILES = {
    "a.py": "from b import VALUE as OTHER\nVALUE = 1\n",
    "b.py": "VALUE = 2\n",
    "parser.py": "class HttpParser:\n    def parse_header(self, line):\n        return line\n",
    "test_values.py": "import unittest, a, b\n\n\nclass Values(unittest.TestCase):\n"
                      "    def test_values(self):\n        self.assertTrue(a.VALUE)\n",
    "src/lib.rs": "mod util;\npub fn total() {}\n",
    "src/util.rs": "pub struct Meter;\n",
    "README.md": "# Fixture\n",
}


def work(*paths):
    return {"summary": "Changed", "edits": [{"path": p, "action": "write", "text": "VALUE = 10\n"} for p in paths],
            "findings": [], "evidence": [], "blockers": [], "next_action": "Verify.",
            "help_request": {"objective": "", "files": []}}


ANSWERS = {"work": work("a.py"), "part-1": work("a.py"), "part-2": work("parser.py")}
INSPECT = {"investigate": {"reply": {"summary": "Looked", "findings": [], "plan": [], "needs_changes": False,
                                     "blockers": []}, "calls": []}}


@unittest.skipUnless(BINARY.is_file(), "build the runtime first: cargo build --release")
class NativeAdmission(unittest.TestCase):
    maxDiff = None

    @staticmethod
    def terminal(command, **options):
        """Run with stderr on a 100x30 terminal and return what was drawn there."""
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
        drawn = bytearray()

        def read():
            try:
                while chunk := os.read(master, 4096):
                    drawn.extend(chunk)
            except OSError:
                pass
        reader = threading.Thread(target=read)
        reader.start()
        process = subprocess.run(command, stdout=subprocess.PIPE, stderr=slave, text=True, **options)
        os.close(slave)
        reader.join(10)
        os.close(master)
        process.stderr = drawn.decode(errors="replace").replace("\r\n", "\n")
        return process

    def run_one(self, native, commands, mock, setup, run=subprocess.run):
        base = Path(self.enterContext(guarded(".velocity-admit-")))
        repo = base / "repo"
        git = {"PATH": os.environ["PATH"], "HOME": str(base), "GIT_AUTHOR_DATE": "2026-01-01T00:00:00+00:00",
               "GIT_COMMITTER_DATE": "2026-01-01T00:00:00+00:00", "GIT_CONFIG_GLOBAL": os.devnull}
        for where, files in ((repo, FILES), (base / "lib", {"value.py": "LIB = 1\n"})):
            for name, text in files.items():
                (where / name).parent.mkdir(parents=True, exist_ok=True)
                (where / name).write_text(text)
            for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "base"]):
                subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=where,
                               env=git, check=True)
        (base / "mock.json").write_text(json.dumps(mock))
        workspace = base / "state/workspaces" / hashlib.sha256(os.fsencode(repo.resolve())).hexdigest()
        if setup:
            setup(base, repo, workspace)
        env = {"PATH": os.environ["PATH"], "HOME": str(base), "LANG": "C.UTF-8", "AUTOROUTER_CONTEXT": "0",
               "PYTHONPATH": str(ROOT / "src"), "AUTOROUTER_HOME": str(base / "state"),
               "XDG_STATE_HOME": str(base / "xdg"), "XDG_CONFIG_HOME": str(base / "config"),
               "AUTOROUTER_RELEASE": str(ROOT), "AUTOROUTER_TRACE_ADMISSION": "1",
               "AUTOROUTER_NATIVE_FUSION": "1" if native else "0", "AUTOROUTER_ROUTE_BINARY": str(BINARY)}
        program = [str(BINARY)] if native else [sys.executable, "-m", "autorouter.native"]
        steps, backends, task = [], [], ""
        for args in commands:
            if callable(args):
                args(base, repo, workspace, task)
                continue
            words = [w.replace("{task}", task).replace("{base}", str(base)) for w in args]
            options = {} if run is self.terminal else {"capture_output": True, "text": True}
            done = run([*program, "run", *words], cwd=repo, env=env, stdin=subprocess.DEVNULL, timeout=120,
                       **options)
            if run is self.terminal:
                self.screens.append(done.stderr)
            trace = [line for line in done.stderr.splitlines() if line.startswith("AutoRouter admission: ")]
            backends.append(trace[0].partition(": ")[2] if trace else None)
            try:
                output = json.loads(done.stdout)
                task = output.get("id", task)
            except ValueError:
                output = done.stdout
            # Only the refusal text is compared: each parser words its own usage line.
            error = [line.partition("error: ")[2] or line.partition("AutoRouter Fusion: ")[2]
                     for line in done.stderr.splitlines()
                     if "error: " in line or line.startswith("AutoRouter Fusion: ")]
            steps.append({"exit": done.returncode, "output": output, "error": error})
        journal, states = [], []
        for database in (base / "state").glob("workspaces/*/fusion/tasks.sqlite"):
            with sqlite3.connect(database) as db:
                journal = [kind for (kind,) in db.execute("SELECT kind FROM events ORDER BY seq") if kind != "admitted"]
                states = [json.loads(raw) for (raw,) in db.execute("SELECT state FROM tasks ORDER BY rowid")]
        return self.normalize({"steps": steps, "journal": journal, "state": states}, base), backends

    def normalize(self, record, base):
        identifiers = {}

        def number(value, kind):
            return identifiers.setdefault(value, f"<{kind}{len(identifiers)}>")

        def text(value):
            value = value.replace(str(base), "<base>")
            value = re.sub(r"workspaces/[0-9a-f]{64}", "workspaces/<workspace>", value)
            value = re.sub(r"\b[0-9a-f]{40}\b", lambda m: number(m[0], "commit"), value)
            value = re.sub(r"\b[0-9a-f]{24}\b", lambda m: number(m[0], "task"), value)
            return re.sub(r"\b\d+\.\d+s\b", "<time>", value)

        def walk(value):
            if isinstance(value, dict):
                value = {k: v for k, v in value.items() if not (k == "context" and "tool_result_bytes" in (v or {}))}
                return {text(k): "<volatile>" if k in VOLATILE and v is not None else walk(v)
                        for k, v in sorted(value.items())}
            if isinstance(value, list):
                return [walk(v) for v in value]
            return text(value) if isinstance(value, str) else value

        return walk(record)

    def both(self, *commands, mock=None, setup=None, fallback=None, volatile=()):
        mock = ANSWERS if mock is None else mock
        python, _ = self.run_one(False, commands, mock, setup)
        native, backends = self.run_one(True, commands, mock, setup)
        expected = f"compatibility backend ({fallback})" if fallback else "native"
        self.assertEqual(set(backends), {expected})
        for record in (python, native):
            self.mask(record, volatile)
        self.assertEqual(self.unquoted(native), self.unquoted(python))
        return native

    @staticmethod
    def unquoted(record):
        """Python releases differ in whether argparse quotes the valid choices."""
        return json.loads(re.sub(r"choose from [^)]*\)", lambda m: m[0].replace("'", ""), json.dumps(record)))

    def mask(self, value, keys):
        for key, item in value.items() if isinstance(value, dict) else enumerate(value) if isinstance(value, list) else ():
            if key in keys:
                value[key] = "<volatile>"
            else:
                self.mask(item, keys)

    def run_args(self, goal="Fix the value", *extra):
        return [goal, "--provider", "mock", "--mock", "{base}/mock.json", "--quiet", *extra]

    def test_one_shot_records_and_publication(self):
        record = self.both(self.run_args("Fix the value", "--file", "a.py", "--verify", CHECK,
                                         "--agent", "off", "--mode", "eco"))
        self.assertEqual(record["state"][0]["status"], "verified")

    def test_decomposition_graph_policy_and_context(self):
        def setup(base, repo, workspace):
            (base / "policy.json").write_text(json.dumps({
                "strategy_utility": {"parallel": 0.5}, "phase_calls": {"review": 1},
                "provider_prior": {"mock": 0.1}, "verification_seconds": 30}))
            (base / "graph.json").write_text(json.dumps({"tasks": [
                {"id": "one", "objective": "Edit a", "files": ["a.py"], "depends_on": []},
                {"id": "two", "objective": "Edit the parser", "files": ["parser.py"], "depends_on": ["one"]}]}))
        shared = ["--file", "a.py", "--file", "parser.py", "--verify", CHECK, "--plan-only"]
        for extra in (["--mode", "turbo", "--policy", "{base}/policy.json"],
                      ["--graph", "{base}/graph.json"],
                      ["--share-relevant", "--context", "README.md"]):
            with self.subTest(extra=extra):
                self.both(self.run_args("Fix parse_header in the HttpParser", *shared, *extra), setup=setup)

    def test_specification_files_and_budgets(self):
        def setup(base, repo, workspace):
            (base / "spec.md").write_text("Keep the value an integer. Ünïcode survives.\n")
        for extra in (["--spec", "{base}/spec.md"], ["--budget", "deep"], ["--unrestricted"],
                      ["--max-tokens", "9000", "--max-calls", "3", "--effort", "high"]):
            with self.subTest(extra=extra):
                self.both(self.run_args("Investigate and repair the values", *extra), mock=INSPECT, setup=setup)

    def test_agentic_admission_pins_repositories_and_toolchains(self):
        def dirty(base, repo, workspace, task):
            (repo / "new.py").write_text("NEW = 1\n")
            (repo / ".env").write_text("TOKEN=" + "x" * 30 + "\n")
        for extra in (["--dirty", "committed"], ["--dirty", "snapshot"], []):
            with self.subTest(extra=extra):
                self.both(dirty, self.run_args("Inspect the project", "--repo", "lib={base}/lib",
                                               "--verify-in", "lib=python3 -V", "--toolchain", "none", *extra),
                          mock=INSPECT,
                          # A snapshot commit carries the time it was taken, and the prompt names it.
                          volatile=("prompt_sha256",) if "snapshot" in extra else ())

    def test_saved_workspace_registration(self):
        def setup(base, repo, workspace):
            workspace.mkdir(parents=True)
            (workspace / "fusion-workspace.json").write_text(json.dumps({
                "repos": {"lib": str(base / "lib")}, "verify": {"main": [CHECK], "lib": ["python3 -V"]},
                "toolchains": {"main": ["none"]}, "dirty": "committed"}))
        self.both(self.run_args("Inspect the project", "--workspace"), mock=INSPECT, setup=setup)

    def test_memory_and_skills_reach_agentic_prompts(self):
        def setup(base, repo, workspace):
            vault, skill = base / "vault", base / "skill.md"
            vault.mkdir()
            (vault / "values.md").write_text("# Values\nThe project values must stay integers.\n")
            (vault / "old.md").write_text("---\ngit_revision: " + "0" * 40 + "\n---\nInspect values elsewhere.\n")
            skill.write_text("Prefer small changes.\n")
            workspace.mkdir(parents=True)
            (workspace / "profile.json").write_text(json.dumps({
                "schema": 1, "root": str(repo), "hosts": ["codex", "local"], "vault": str(vault),
                "skills": {"small": str(skill)},
                "skill_hashes": {"small": hashlib.sha256(skill.read_bytes()).hexdigest()}}))
        record = self.both(self.run_args("Inspect the project values", "--memory", "--skill", "small"),
                           mock=INSPECT, setup=setup)
        self.assertGreater(record["state"][0]["attempts"][0]["prompt_parts_bytes"].get("knowledge", 0), 100)

    def test_memory_and_skills_reach_one_shot_workers(self):
        def setup(base, repo, workspace):
            vault = base / "vault"
            vault.mkdir()
            (vault / "values.md").write_text("# Values\nThe project values must stay integers.\n")
            workspace.mkdir(parents=True)
            (workspace / "profile.json").write_text(json.dumps(
                {"schema": 1, "root": str(repo), "hosts": ["codex"], "vault": str(vault)}))
        record = self.both(self.run_args("Fix the project value", "--file", "a.py", "--verify", CHECK,
                                         "--agent", "off", "--memory"), setup=setup)
        parts = record["state"][0]["attempts"][0]["prompt_parts_bytes"]
        self.assertGreater(parts["knowledge"], 100)

    def test_read_only_diagnostics(self):
        ask = "Run the tests and report the git status. Do not modify any source code."
        failing = {"tests/test_fail.py": "import unittest\n\n\nclass Fails(unittest.TestCase):\n"
                                         "    def test_fails(self):\n        self.assertEqual(1, 2)\n",
                   "docs/roadmap.md": "# Roadmap\n" + "next\n" * 200}

        def commit(base, repo, workspace):
            for name, text in failing.items():
                (repo / name).parent.mkdir(exist_ok=True)
                (repo / name).write_text(text)
            git = {"PATH": os.environ["PATH"], "HOME": str(base), "GIT_AUTHOR_DATE": "2026-01-01T00:00:00+00:00",
                   "GIT_COMMITTER_DATE": "2026-01-01T00:00:00+00:00", "GIT_CONFIG_GLOBAL": os.devnull}
            for args in (["add", "-A"], ["commit", "-qm", "failing"]):
                subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=repo,
                               env=git, check=True)
        record = self.both([ask, "--quiet"])
        self.assertEqual("diagnostic", record["state"][0]["strategy"])
        record = self.both([ask, "--quiet"], setup=commit)
        self.assertIn("FAIL [main]", record["state"][0]["nodes"]["diagnose"]["handoff"]["summary"])
        self.both(["Check the dependencies", "--quiet", "--diagnostic", "on", "--repo", "lib={base}/lib",
                   "--verify", CHECK, "--verify-in", "lib=python3 -c 'raise SystemExit(3)'", "--toolchain", "none"],
                  ["--resume", "{task}", "--quiet", "--retry-incomplete"])
        # No test command at all, and a repository that needs a toolchain nobody granted.
        self.both(["Inspect the dependencies", "--quiet", "--diagnostic", "on", "--toolchain", "none"],
                  setup=lambda base, repo, workspace: None)

        def rust(base, repo, workspace):
            (repo / "Cargo.toml").write_text("[package]\nname='x'\nversion='0.1.0'\nedition='2021'\n")
        record = self.both([ask, "--quiet", "--dirty", "committed"], setup=rust)
        self.assertIn("Missing toolchain", record["state"][0]["error"])

    def test_pause_resume_restart_and_refusals(self):
        def answer(base, repo, workspace, task):
            (base / "mock.json").write_text(json.dumps(ANSWERS))
        first = self.run_args("Fix the value", "--file", "a.py", "--verify", CHECK, "--agent", "off")
        resume = ["--resume", "{task}", "--mock", "{base}/mock.json", "--quiet"]
        self.both(first, resume, resume + ["--retry-incomplete", "--max-tokens", "300"], answer,
                  resume + ["--retry-incomplete", "--max-tokens", "90000", "--max-calls", "9"], resume,
                  ["--resume", "{task}", "--restart"], mock={})
        self.both(first, resume + ["--restart"], mock={})

    def test_older_checkpoints(self):
        def age(base, repo, workspace, task):
            with sqlite3.connect(workspace / "fusion/tasks.sqlite") as db:
                state = json.loads(db.execute("SELECT state FROM tasks").fetchone()[0])
                del state["orchestration"], state["agent_allowed"]
                state["harness"] = "5.0.0"
                db.execute("UPDATE tasks SET state=?", (json.dumps(state),))
        first = self.run_args("Fix the value", "--file", "a.py", "--verify", CHECK, "--agent", "off")
        resume = ["--resume", "{task}", "--mock", "{base}/mock.json", "--quiet", "--retry-incomplete"]
        self.both(first, age, resume, resume + ["--migrate"], mock={})

    def test_refused_requests_write_nothing(self):
        cases = [
            ["Fix the value", "--jobs", "9"], ["Fix the value", "--mode", "fast"], ["--quiet"],
            self.run_args("Fix the value", "--file", "a.py"),
            self.run_args("Fix the value", "--file", "test_values.py", "--verify", CHECK),
            self.run_args("Fix the value", "--file", "../x", "--verify", CHECK),
            self.run_args("Fix the value", "--repair"),
            self.run_args("Fix the value", "--context-bytes", "1024"),
            self.run_args("Fix the value", "--budget", "research"),
            self.run_args("Fix the value", "--strategy", "consensus"),
            self.run_args("Fix the value", "--claude", "debugging", "--file", "a.py", "--verify", CHECK,
                          "--agent", "off", "--read-only"),
            self.run_args("Fix the value", "--resume", "nothex"),
            ["Fix the value", "--mode", "manual"],
            ["Fix the value", "--provider", "mock"],
            ["Fix the value", "--provider", "anthropic"],
            ["Fix the value", "--provider", "local"],
            ["Fix the value", "--provider", "openai", "--collaborate-with", "openai"],
        ]
        for args in cases:
            with self.subTest(args=args):
                fallback = None
                record = self.both(args, fallback=fallback)
                self.assertEqual(record["state"], [])
                self.assertNotEqual(record["steps"][0]["exit"], 0)

    def test_messages_that_are_not_work_start_nothing(self):
        record = self.both(["hello"], ["what is the status?"], ["fix it"], ["/status"], ["what do you mean"],
                           self.run_args("Fix the value", "--file", "a.py", "--verify", CHECK, "--agent", "off"),
                           ["did the tests pass?"], ["is it done yet?"])
        self.assertEqual(len(record["state"]), 1)

    def test_split_view_runs_natively(self):
        self.both(self.run_args("Fix the value", "--file", "a.py", "--verify", CHECK, "--agent", "off", "--split"))

    def test_split_screen_in_a_terminal(self):
        args = [w for w in self.run_args("Fix the value", "--file", "a.py", "--verify", CHECK, "--agent", "off",
                                         "--split") if w != "--quiet"]
        frames = []
        for native in (False, True):
            self.screens = []
            self.run_one(native, [args], ANSWERS, None, run=self.terminal)
            (screen,) = self.screens
            self.assertEqual(1, screen.count("\x1b[?1049h"))
            self.assertEqual(1, screen.count("\x1b[?1049l"), screen[-300:])
            frame = screen.split("\x1b[H\x1b[2J")[-1].split("\x1b[?1049l")[0]
            frames.append(re.sub(r"Fusion [0-9a-f]{24}  \d+\.\ds", "Fusion <task>", frame))
        self.assertEqual(*frames)

    def test_claude_wording_no_longer_leaves_the_native_path(self):
        self.both(self.run_args("Fix the value without asking anyone but claude", "--file", "a.py", "--verify",
                                CHECK, "--agent", "off"))


if __name__ == "__main__":
    unittest.main()
