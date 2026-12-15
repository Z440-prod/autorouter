"""The Rust orchestrator must do what the Python one does: same report, same bytes sent to providers,
same journal, same published files. Each scenario runs once per orchestrator from identical repositories."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import signal
import sqlite3
import subprocess
import sys
import threading
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fixture_guard import guarded  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(os.environ.get("AUTOROUTER_TEST_RUNTIME")
              or ROOT / "runtime/target/release/autorouter-runtime")
FAKE = ROOT / "tests/fixtures/fake_codex.py"
CHECK = "python3 -m unittest -q"
TEST = """import unittest, a, b


class Values(unittest.TestCase):
    def test_values(self):
        self.assertEqual((a.VALUE, b.VALUE), (10, 20))
"""
VOLATILE = {"updated", "created", "seconds", "elapsed", "wall_seconds", "reset", "request_seconds"}


def work(*edits, **extra):
    return {"summary": "Changed", "edits": [{"path": p, "action": "write", "text": t} for p, t in edits],
            "findings": [], "evidence": [], "blockers": [], "next_action": "Verify.",
            "help_request": {"objective": "", "files": []}, **extra}


A, B = ("a.py", "VALUE = 10\n"), ("b.py", "VALUE = 20\n")
BOTH = work(A, B)


@unittest.skipUnless(BINARY.is_file(), "build the runtime first: cargo build --release")
class NativeFusion(unittest.TestCase):
    maxDiff = None

    def run_one(self, native, local, codex, commands, files, mock=None):
        base = Path(self.enterContext(guarded(".velocity-fusion-")))
        repo, codex_home = base / "repo", base / "codex"
        repo.mkdir()
        codex_home.mkdir()
        for name, text in {"a.py": "VALUE = 1\n", "b.py": "VALUE = 2\n", "test_values.py": TEST,
                           **files}.items():
            (repo / name).write_text(text)
        when = "2026-01-01T00:00:00+00:00"
        git = {"PATH": os.environ["PATH"], "HOME": str(base), "GIT_AUTHOR_DATE": when,
               "GIT_COMMITTER_DATE": when, "GIT_CONFIG_GLOBAL": os.devnull}
        for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "base"]):
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=repo,
                           env=git, check=True)
        (base / "mock.json").write_text(json.dumps(mock or {}))
        lib = base / "lib"  # a second repository an operator may authorize
        lib.mkdir()
        (lib / "value.py").write_text("LIB = 1\n")
        for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "base"]):
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=lib,
                           env=git, check=True)
        sent, answers = [], {k: list(v) if isinstance(v, list) else v for k, v in local.items()}

        class Handler(BaseHTTPRequestHandler):
            def reply(self):
                raw = self.rfile.read(int(self.headers.get("content-length", 0)))
                if self.path.endswith("/models"):
                    status, body = 200, {"data": [{"id": "fixture-model"}]}
                else:
                    request = json.loads(raw)
                    sent.append(request)
                    task = json.loads(request["messages"][-1]["content"])["task"]
                    answer = answers[task]
                    answer = answer.pop(0) if isinstance(answer, list) else answer
                    status = answer if isinstance(answer, int) else 200
                    text = answer if isinstance(answer, str) else json.dumps(answer)
                    body = {"choices": [{"message": {"content": text}}],
                            "usage": {"prompt_tokens": 100, "completion_tokens": 20}}
                self.send_response(status)
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

            do_GET = do_POST = reply

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        (codex_home / "scenario.json").write_text(json.dumps({
            "answers": codex, "limits": {"ordinaryUsageAllowed": True, "rateLimits": {
                "primary": {"usedPercent": 5}, "credits": {"hasCredits": False, "unlimited": False}}}}))
        env = {"PATH": os.environ["PATH"], "HOME": str(base), "LANG": "C.UTF-8", "AUTOROUTER_CONTEXT": "0",
               "AUTOROUTER_HOME": str(base / "state"), "XDG_STATE_HOME": str(base / "xdg"),
               "AUTOROUTER_RELEASE": str(ROOT), "CODEX_HOME": str(codex_home),
               "AUTOROUTER_OFFICIAL_CODEX": str(FAKE),
               "AUTOROUTER_NATIVE_FUSION": "1" if native else "0"}

        def command(args, **options):
            return subprocess.run([BINARY, *args], cwd=repo, env=env, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=120, **options)

        done = command(["connect", "local", "--url", f"http://127.0.0.1:{server.server_address[1]}/v1"])
        self.assertEqual(done.returncode, 0, done.stderr)
        steps, task = [], ""
        for args in commands:
            if callable(args):
                steps.append(args(command, repo, env, task))
                continue
            done = command([word.replace("{task}", task).replace("{base}", str(base)) for word in args])
            try:
                output = json.loads(done.stdout)
                task = output.get("id", task)
            except ValueError:
                output = done.stdout
            steps.append({"exit": done.returncode, "output": output,
                          "error": done.stderr[-400:] if done.returncode == 1 else ""})
        log = codex_home / "log.jsonl"
        official = [json.loads(line) for line in log.read_text().splitlines()] if log.is_file() else []
        # What the official client was told: thread settings (with the tools), prompts and tool answers.
        rpc = [{k: v for k, v in entry.items() if k in ("method", "params", "answer")} for entry in official
               if entry.get("method") in ("thread/start", "thread/resume", "turn/start") or "answer" in entry]
        databases = list((base / "state").glob("workspaces/*/fusion/tasks.sqlite"))
        journal, states = [], []
        if databases:
            with sqlite3.connect(databases[0]) as db:
                journal = [kind for (kind,) in db.execute("SELECT kind FROM events ORDER BY seq")]
                states = [self.state(json.loads(raw)) for (raw,) in db.execute("SELECT state FROM tasks")]
        logs = [[json.loads(line) for line in path.read_text().splitlines()]
                for path in sorted((base / "state").glob("workspaces/*/fusion/*/agent-tools.jsonl"))]
        for entry in (entry for log in logs for entry in log):
            if entry["tool"] == "run_command":
                del entry["chars"]  # the transcript starts with its duration
        published = {}
        for where in (repo, lib):
            refs = subprocess.run(["git", "for-each-ref", "--format=%(refname)", "refs/heads/autorouter"],
                                  cwd=where, env=git, capture_output=True, text=True).stdout.split()
            for number, ref in enumerate(sorted(refs)):
                published[f"{where.name}{number}"] = "".join(subprocess.run(
                    ["git", *args], cwd=where, env=git, capture_output=True, text=True).stdout
                    for args in (["diff", "HEAD", ref], ["rev-list", "--count", f"HEAD..{ref}"]))
        return self.normalize({"steps": steps, "sent": sent, "published": published,
                               "journal": journal, "state": states, "tools": logs, "rpc": rpc}, base, server.server_address[1])

    @staticmethod
    def state(state):
        """The parts of a checkpoint that describe what the task did."""
        kept = {k: state.get(k) for k in ("status", "strategy", "error", "failure", "agent_plan", "recovery", "tools",
                                          "preflight", "stalled", "unpublished", "branches", "budget", "escalated")}
        kept["nodes"] = state.get("nodes")
        kept["attempts"] = [{k: a.get(k) for k in ("node", "role", "status", "failure", "tool_calls", "verified",
                                                   "joint_verification", "prompt_parts_bytes", "reserved_tokens",
                                                   "context") if k != "context" or k in a}
                            for a in state.get("attempts", [])]
        kept["verification"] = [{k: v.get(k) for k in ("argv", "exit_code", "passed", "repository", "revision")}
                                for v in state.get("verification") or []]
        integration = state.get("integration") or {}
        kept["integration"] = {k: integration.get(k) for k in ("commit", "changed", "commits")}
        return kept

    keep_context = False  # Python records no measurements, so comparisons drop them

    def normalize(self, record, base, port):
        identifiers = {}

        def number(match, kind):
            return identifiers.setdefault(match, f"<{kind}{len(identifiers)}>")

        def text(value):
            value = value.replace(str(base), "<base>").replace(str(port), "<port>")
            value = re.sub(r"\b[0-9a-f]{64}\b", lambda m: "<sha256>", value)
            value = re.sub(r"\b[0-9a-f]{40}\b", lambda m: number(m[0], "commit"), value)
            value = re.sub(r"\b[0-9a-f]{24}\b", lambda m: number(m[0], "task"), value)
            value = re.sub(r"\bin \d+\.\d+s\b", "in <time>", value)  # command and test durations
            return re.sub(r"until \d{4}-\d\d-\d\d \d\d:\d\d:\d\d \S+", "until <time>", value)

        def walk(value):
            if isinstance(value, dict):
                value = {k: v for k, v in value.items() if not (k == "context" and not self.keep_context and "tool_result_bytes" in (v or {}))}
                return {text(k): "<volatile>" if k in VOLATILE and v is not None else walk(v)
                        for k, v in sorted(value.items())}
            if isinstance(value, list):
                return [walk(v) for v in value]
            return text(value) if isinstance(value, str) else value

        return walk(record)

    def both(self, commands, local=None, codex=None, files=None, concurrent=False, mock=None, aborted=False):
        records = [self.run_one(native, local or {}, codex or {}, commands, files or {}, mock)
                   for native in (False, True)]
        python, native = records
        self.assertNotIn("admitted", python["journal"])
        # The journal proves which orchestrator ran; apart from that marker they must agree.
        self.assertIn("admitted", native["journal"], native["steps"])
        journal = [kind for kind in native["journal"] if kind != "admitted"]
        native["journal"] = journal
        if aborted:
            # Intentional: a signal kills the running command at once. Python waits for it to end and then logs it.
            python["tools"] = [[e for e in log if e["tool"] != "run_command"] for log in python["tools"]]
        if concurrent:
            # Two providers finish in either order; what was journalled and sent must still agree.
            for record in (python, native):
                record["journal"] = sorted(record["journal"])
                record["sent"] = sorted(record["sent"], key=json.dumps)
        differences = list(self.differences(python, native))
        self.assertEqual(differences[:8], [], f"{len(differences)} differences")
        return native

    def differences(self, a, b, at=""):
        if isinstance(a, dict) and isinstance(b, dict):
            for key in sorted(set(a) | set(b)):
                if key not in a or key not in b:
                    yield f"{at}.{key}: {'only native' if key in b else 'only python'} {str(b.get(key, a.get(key)))[:90]}"
                else:
                    yield from self.differences(a[key], b[key], f"{at}.{key}")
        elif isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
            for index, (x, y) in enumerate(zip(a, b)):
                yield from self.differences(x, y, f"{at}[{index}]")
        elif a != b:
            yield f"{at}: python {str(a)[:150]!r} native {str(b)[:150]!r}"

    @staticmethod
    def run_args(*extra, files=("a.py", "b.py"), provider="local", check=CHECK, goal="Set the new values"):
        args = ["run", "--provider", provider, "--quiet"]
        for path in files:
            args += ["--file", path]
        return args + (["--verify", check] if check else []) + [*extra, goal]

    def last(self, record):
        return record["steps"][-1]["output"]

    def test_verified_publication(self):
        record = self.both([self.run_args()], {"work": BOTH})
        self.assertEqual(self.last(record)["status"], "verified")
        self.assertEqual(len(record["published"]), 1)

    def test_parallel_workers_and_a_model_plan(self):
        parts = {"part-1": work(A), "part-2": work(B)}
        pair = ("--mode", "turbo", "--strategy", "parallel", "--jobs", "2", "--collaborate-with", "openai")
        record = self.both([self.run_args(*pair)], parts, parts, concurrent=True)
        self.assertEqual(self.last(record)["status"], "verified")
        plan = {"tasks": [{"id": "one", "objective": "first", "files": ["a.py"], "depends_on": []},
                          {"id": "two", "objective": "second", "files": ["b.py"], "depends_on": ["one"]}]}
        coupled = {"a.py": "import b\nVALUE = 1\n"}  # one import group, so a model must plan the split
        answers = {"plan": plan, "one": work(A), "two": work(B), "summary": {"summary": "Both done"}}
        record = self.both([self.run_args("--strategy", "delegated", "--mode", "deep", "--max-calls", "8", "--max-tokens", "100000",
                                          provider="openai")],
                           codex=answers, files=coupled)
        self.assertEqual(self.last(record)["synthesis"], "Both done")
        record = self.both([self.run_args("--strategy", "delegated")], {"plan": {"tasks": []}}, files=coupled)
        self.assertEqual(self.last(record)["status"], "failed")

    def test_failed_verification_then_repair(self):
        wrong = work(A, ("b.py", "VALUE = 19\n"))
        record = self.both(
            [self.run_args(), ["run", "--resume", "{task}", "--quiet", "--retry-incomplete"],
             ["run", "--resume", "{task}", "--quiet", "--retry-incomplete", "--repair"]],
            {"work": wrong, "repair": work(B)})
        self.assertEqual(record["steps"][0]["output"]["failure"], "test_failure")
        self.assertEqual(self.last(record)["status"], "verified")

    def test_malformed_blocked_and_unauthorized_handoffs(self):
        for name, answer in {"not json": "no", "outside": work(("test_values.py", "x\n")),
                             "no edits": work(), "blocked": work(blockers=["Need the schema"])}.items():
            with self.subTest(name):
                record = self.both([self.run_args()], {"work": answer})
                self.assertEqual(self.last(record)["status"], "paused")

    def test_provider_failures_and_the_circuit_breaker(self):
        for status in (500, 401, 429):
            with self.subTest(status):
                self.both([self.run_args(), self.run_args(goal="Set the values again")], {"work": status})

    def test_budgets(self):
        parts = {"part-1": work(A), "part-2": work(B)}
        for extra in (["--max-calls", "1"], ["--max-tokens", "3000"], ["--context-bytes", "9000", "--max-output", "100"]):
            with self.subTest(extra):
                self.both([self.run_args("--mode", "turbo", "--strategy", "parallel", "--collaborate-with",
                                         "openai", *extra)], parts, parts, concurrent=True)

    def test_plan_only_then_resume(self):
        record = self.both([self.run_args("--plan-only"), ["run", "--resume", "{task}", "--quiet"]], {"work": BOTH})
        self.assertEqual(self.last(record)["status"], "verified")

    def test_multi_provider_review_consensus_and_help(self):
        finding = {"findings": [{"path": "a.py", "symbol": "VALUE", "problem": "unchecked", "quote": "VALUE = 10",
                                 "severity": "low", "resolution": "add a test", "verification": "run it"}]}
        record = self.both([self.run_args("--review", "openai")], {"work": BOTH},
                           {"candidate-review": finding})
        self.assertEqual(self.last(record)["review"]["status"], "advisory")
        report = lambda text: work(findings=[text], evidence=[{"path": "a.py", "quote": "VALUE = 1"}])
        consensus = ["run", "--provider", "local", "--collaborate-with", "openai", "--mode", "deep",
                     "--strategy", "consensus", "--context", "a.py", "--quiet", "Review the values"]
        answers = {"review-a": report("fine"), "review-b": report("risky"), "adjudication": {},
                   "summary": {"summary": "They disagree"}}
        self.both([consensus], answers, answers, concurrent=True)
        stuck = work(blockers=["Which value?"], help_request={"objective": "Say the value", "files": ["a.py"]})
        record = self.both(
            [self.run_args("--collaborate-with", "openai", "--strategy", "delegated", "--mode", "turbo",
                           "--max-calls", "8", "--max-tokens", "100000")],
            {"plan": {"tasks": [{"id": "one", "objective": "o", "files": ["a.py", "b.py"], "depends_on": []}]},
             "one": [stuck, BOTH]}, {"help": {"summary": "Use ten"}}, files={"a.py": "import b\nVALUE = 1\n"})
        self.assertIn("help-received", record["journal"], record["steps"])
        self.assertEqual(self.last(record)["status"], "verified")

    def test_openai_routing_and_manual_overrides(self):
        for extra in ([], ["--mode", "deep"], ["--mode", "eco"], ["--model", "gpt-x"], ["--effort", "low"]):
            with self.subTest(extra):
                self.both([self.run_args(*extra, provider="openai")], codex={"work": BOTH})

    def test_acceptance_files_cannot_be_rewritten_by_the_check(self):
        files = {"check.py": "open('test_values.py', 'w').write('')\n"}
        record = self.both([self.run_args(check="python3 check.py")], {"work": BOTH}, files=files)
        self.assertEqual(self.last(record)["status"], "failed")

    def test_checks_run_in_the_same_sandbox(self):
        probe = """import os, resource, socket, sys
assert sorted(k for k in os.environ if k != "LC_CTYPE") == ["HOME", "LANG", "PATH", "PWD", "PYTHONDONTWRITEBYTECODE"], sorted(os.environ)
assert os.environ["HOME"] == "/tmp" and os.environ["PATH"] == "/bin:/usr/bin"
assert resource.getrlimit(resource.RLIMIT_NOFILE)[0] == 256
assert resource.getrlimit(resource.RLIMIT_FSIZE)[0] == 1048576
assert not os.path.exists("/home") and not os.path.exists("/etc/passwd")
assert not os.path.exists(".env"), "committed credential file reached the check"
assert not os.path.lexists("escape"), "a symlink leaving the tree was recreated"
assert os.path.islink("inside") and not os.path.exists("key.txt")
assert [name for _, name in socket.if_nameindex()] == ["lo"], socket.if_nameindex()
"""
        def links(command, repo, env, task):
            os.symlink("/etc/passwd", repo / "escape")
            os.symlink("a.py", repo / "inside")
            git = {"PATH": os.environ["PATH"], "HOME": str(repo.parent), "GIT_CONFIG_GLOBAL": os.devnull,
                   "GIT_AUTHOR_DATE": "2026-01-02T00:00:00+00:00",
                   "GIT_COMMITTER_DATE": "2026-01-02T00:00:00+00:00"}
            for args in (["add", "-A", "-f"], ["commit", "-qm", "links"]):
                subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=repo,
                               env=git, check=True)
            return "committed"

        files = {"check.py": probe, ".env": "TOKEN=1\n",
                 "key.txt": "password = 'abcdefghijklmnop'\n"}
        record = self.both([links, self.run_args(check="python3 check.py")], {"work": BOTH}, files=files)
        self.assertEqual(self.last(record)["status"], "verified", record)

    def test_a_killed_orchestrator_resumes(self):
        def kill(command, repo, env, task):
            fixture = repo.parent / "mock.json"
            fixture.write_text(json.dumps({"work": BOTH}))
            args = [str(BINARY), *self.run_args("--mock", str(fixture), provider="mock")]
            process = subprocess.Popen(args, cwd=repo, env={**env, "AUTOROUTER_MOCK_DELAY": "20"},
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                       start_new_session=True)
            found = self.dispatched(env, process)
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=30)
            done = command(["run", "--resume", found, "--retry-incomplete", "--mock", str(fixture), "--quiet"])
            output = json.loads(done.stdout)
            return {"exit": done.returncode, "status": output["status"],
                    "attempts": [a["status"] for a in output["attempts"]]}

        record = self.both([kill])
        self.assertEqual(record["steps"][0]["status"], "verified")
        self.assertEqual(record["steps"][0]["attempts"], ["lost", "accepted"])

    def dispatched(self, env, process):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and process.poll() is None:
            for database in Path(env["AUTOROUTER_HOME"]).glob("workspaces/*/fusion/tasks.sqlite"):
                try:
                    with sqlite3.connect(database) as db:
                        for ident, state in db.execute("SELECT id, state FROM tasks"):
                            if any(a.get("dispatched") for a in json.loads(state)["attempts"]):
                                return ident
                except sqlite3.OperationalError:
                    pass  # the store is still being created
            time.sleep(0.1)
        self.fail("the provider call was never dispatched")

    def test_cancellation_and_interrupt(self):
        mock = {"work": BOTH}

        def stop(action):
            def step(command, repo, env, task):
                fixture = repo.parent / "mock.json"
                fixture.write_text(json.dumps(mock))
                args = [str(BINARY), *self.run_args("--mock", str(fixture), provider="mock")]
                process = subprocess.Popen(args, cwd=repo, env={**env, "AUTOROUTER_MOCK_DELAY": "20"},
                                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                           start_new_session=True)
                found = self.dispatched(env, process)
                if action == "interrupt":
                    os.killpg(process.pid, signal.SIGINT)
                else:
                    self.assertEqual(command(["control", found, "work", "cancel"]).returncode, 0)
                out, err = process.communicate(timeout=60)
                output = json.loads(out)
                return {"exit": process.returncode, "status": output["status"], "error": output.get("error"),
                        "attempts": [a["status"] for a in output["attempts"]],
                        "nodes": {k: v["status"] for k, v in output["nodes"].items()}}
            return step

        for action in ("cancel", "interrupt"):
            with self.subTest(action):
                record = self.both([stop(action)])
                self.assertEqual(record["steps"][0]["status"], "paused")

    def test_blocked_worker_escalates_to_the_agentic_path(self):
        stuck = work(blockers=["Need to look around"])
        done = {"summary": "Looked", "plan": ["edit"], "needs_changes": False, "blockers": []}
        record = self.both([self.run_args(provider="openai")],
                           codex={"work": stuck, "investigate": done})
        self.assertEqual(self.last(record)["strategy"], "agentic")

    # ---- agentic execution -------------------------------------------------------------------
    def agentic(self, mock, *extra, check=CHECK, then=()):
        args = ["run", "--provider", "mock", "--mock", "{base}/mock.json", "--quiet", "--agent", "on"]
        args += (["--verify", check] if check else []) + [*extra, "Set the new values"]
        record = self.both([args, *then], mock=mock)
        self.assertNotIn("Traceback", str(record["steps"]))
        return record

    def final(self, record):
        state, = record["state"]
        return state

    def test_agentic_implementation_is_verified_and_published(self):
        record = self.agentic({"investigate": turn([("search", {"query": "VALUE"}), ("read_file", {"path": "a.py"})],
                                                   PLAN),
                               "implement": turn([WRITE_A, WRITE_B, RUN], REPORT)})
        self.assertEqual("verified", self.final(record)["status"])
        self.assertIn("+VALUE = 10", record["published"]["repo0"])
        self.assertEqual(["search", "read_file", "write_file", "write_file", "run_command"],
                         [e["tool"] for e in record["tools"][0]])

    def test_agentic_repair_rounds(self):
        wrong = turn([WRITE_A, ("write_file", {"path": "b.py", "content": "VALUE = 19\n"})], REPORT)
        right = turn([WRITE_B], REPORT)
        record = self.agentic({"investigate": turn([], PLAN), "implement": [wrong, right]})
        self.assertEqual("verified", self.final(record)["status"])
        self.assertIn("repair-started", record["journal"])
        record = self.agentic({"investigate": turn([], PLAN), "implement": wrong})
        state = self.final(record)
        self.assertEqual("failed", state["status"])
        self.assertEqual("test_failure", state["failure"])
        self.assertEqual(2, record["journal"].count("repair-started"))
        self.assertEqual({}, record["published"])

    def test_agentic_denials_and_invalid_tool_calls(self):
        calls = [("write_file", {"path": "test_values.py", "content": "pass\n"}), ("shell", {"command": "id"}),
                 ("write_file", {"path": "../escape.py", "content": "x\n"}), ("read_file", {"path": "missing"}),
                 ("delete_file", {"path": "test_values.py"}), WRITE_A, WRITE_B]
        record = self.agentic({"investigate": turn([WRITE_A], PLAN), "implement": turn(calls, REPORT)})
        outcomes = [e["ok"] for e in record["tools"][0]]
        self.assertEqual([False, False, False, False, False, False, True, True], outcomes)
        self.assertEqual("verified", self.final(record)["status"])

    def test_agentic_blockers_recovery_and_resume(self):
        stuck = turn([WRITE_A, WRITE_B], {**REPORT, "blockers": ["Need the schema"]})
        # Without a check nothing is published, so the saved candidate is all a resume starts from.
        record = self.agentic({"investigate": turn([], PLAN), "implement": stuck}, check=None,
                              # commits carry whole seconds: keep the resumed one distinct in both runs
                              then=[lambda *_: time.sleep(1.1), ["run", "--resume", "{task}", "--retry-incomplete", "--quiet",
                                     "--mock", "{base}/mock.json"]])
        self.assertIn("recovery-started", record["journal"])
        self.assertEqual(2, record["journal"].count("finished"), record["steps"][1])
        state = self.final(record)
        self.assertEqual("paused", state["status"])
        self.assertIn("Open blockers: Need the schema", state["error"])

    def test_local_first_accepts_or_escalates(self):
        one = "python3 -c 'import a; assert a.VALUE == 10'"
        wrong = work(("a.py", "VALUE = 3\n"))
        for answers, result in (([work(A)], "verified"), ([wrong, work(A)], "escalated"),
                                ([work(), work(A)], "escalated")):
            with self.subTest(result=result, answers=len(answers)):
                record = self.both([self.run_args("--local-first", files=("a.py",), check=one)], {"work": answers})
                self.assertEqual(result, self.last(record)["local_first_result"]["result"])
        record = self.both([self.run_args("--local-first")], {"work": BOTH})
        self.assertEqual("skipped", self.last(record)["local_first_result"]["result"])

    def test_context_is_measured_per_turn(self):
        """Native only: instructions, evidence, tool traffic and reuse, counted on each attempt."""
        calls = {"investigate": {"calls": [{"tool": "read_file", "args": {"path": "a.py"}}],
                                 "reply": {"summary": "Both values are wrong", "plan": ["set them"],
                                           "needs_changes": True, "blockers": []}},
                 "implement": {"calls": [{"tool": "write_file", "args": {"path": "a.py", "content": "VALUE = 10\n"}},
                                         {"tool": "write_file", "args": {"path": "b.py", "content": "VALUE = 20\n"}}],
                               "reply": {"summary": "Set them", "findings": [], "blockers": [],
                                         "next_action": "Merge."}}}
        self.keep_context = True
        record = self.run_one(True, {}, {}, [self.run_args("--mock", "{base}/mock.json", "--agent", "on", provider="mock")], {}, calls)
        state = record["state"][0]
        self.assertEqual("verified", state["status"], record["steps"])
        measured = [a["context"] for a in state["attempts"]]
        self.assertGreaterEqual(len(measured), 2, record["steps"])
        for turn in measured:
            self.assertGreater(turn["instruction_bytes"], 0)
            self.assertGreater(turn["tool_declaration_bytes"], 0)
            self.assertGreater(turn["tool_result_bytes"], 0)
        self.assertEqual(0, measured[0]["cacheable_prefix_bytes"])
        self.assertGreater(measured[1]["cacheable_prefix_bytes"], 0)

    @staticmethod
    def as_claude(role, blockers=()):
        """The operator's own Claude Code session claims the role and submits, through fusion-mcp."""
        result = {"summary": f"{role} done", "findings": ["looked at a.py"], "blockers": list(blockers),
                  "edits": []}

        def step(command, repo, env, task):
            code = ("from autorouter.fusion_mcp import Server;s=Server();"
                    f"t={{'task':'{task}','node':'claude-{role}'}};token=s.t_claim(t)['claim_token'];"
                    f"s.t_submit({{**t,'claim_token':token,'result':{result!r}}})")
            done = subprocess.run([sys.executable, "-c", code], cwd=repo, capture_output=True, text=True,
                                  env={**env, "PYTHONPATH": str(ROOT / "src")})
            return done.stderr[-400:] or "submitted"
        return step

    def test_claude_roles_pause_for_the_session_and_use_what_it_submits(self):
        mock = {"investigate": turn([], PLAN), "implement": turn([WRITE_A, WRITE_B], REPORT)}
        record = self.agentic(mock, "--claude", "architecture", "--claude", "code-review",
                              then=(self.as_claude("architecture"), self.RESUME,
                                    self.as_claude("code-review"), self.RESUME))
        first, *_, last = [s["output"] for s in record["steps"] if isinstance(s, dict)]
        self.assertIn("claude-architecture", first["error"])
        self.assertEqual("verified", last["status"], record["steps"])

    def test_claude_review_blockers_stop_publication_from_being_called_verified(self):
        mock = {"investigate": turn([], PLAN), "implement": turn([WRITE_A, WRITE_B], REPORT)}
        record = self.agentic(mock, "--claude", "code-review",
                              then=(self.as_claude("code-review", ["b.py is unsafe"]), self.RESUME))
        self.assertIn("b.py is unsafe", record["steps"][-1]["output"]["error"])

    @staticmethod
    def remock(**mock):
        def step(command, repo, env, task):
            (repo.parent / "mock.json").write_text(json.dumps(mock))
            time.sleep(1.1)  # commits carry whole seconds: keep later ones distinct in both runs
            return "changed the fixture"
        return step

    RESUME = ["run", "--resume", "{task}", "--retry-incomplete", "--quiet", "--mock", "{base}/mock.json"]

    def test_resume_after_publication_adds_to_the_branch(self):
        stuck = {**REPORT, "blockers": ["Need the schema"]}
        note = ("write_file", {"path": "note.py", "content": "NOTE = 1\n"})
        first = {"investigate": turn([], PLAN), "implement": turn([WRITE_A, WRITE_B], stuck)}
        second = self.remock(investigate=turn([], PLAN), implement=turn([note], stuck))
        third = self.remock(investigate=turn([], PLAN), implement=turn([], REPORT))
        record = self.agentic(first, then=[second, self.RESUME, third, self.RESUME, self.RESUME])
        runs = [step for step in record["steps"] if isinstance(step, dict)]
        self.assertEqual(["paused", "paused", "verified", "verified"],
                         [step["output"]["status"] for step in runs], runs)
        (history,) = record["published"].values()
        self.assertIn("+NOTE = 1", history)
        self.assertTrue(history.endswith("\n2\n"), history)  # the first publication and one on top of it

    def test_resume_leaves_a_branch_somebody_else_changed(self):
        stuck = {**REPORT, "blockers": ["Need the schema"]}

        def meddle(command, repo, env, task):
            git = ["git", "-c", "user.name=u", "-c", "user.email=u@invalid"]
            branch = "refs/heads/autorouter/fusion/" + task
            tree = subprocess.run([*git, "rev-parse", branch + "^{tree}"], cwd=repo, capture_output=True,
                                  text=True, check=True).stdout.strip()
            commit = subprocess.run([*git, "commit-tree", tree, "-p", branch, "-m", "operator"], cwd=repo,
                                    capture_output=True, text=True, check=True).stdout.strip()
            subprocess.run([*git, "update-ref", branch, commit], cwd=repo, check=True)
            return "committed on the task branch"

        note = ("write_file", {"path": "note.py", "content": "NOTE = 1\n"})
        later = self.remock(investigate=turn([], PLAN), implement=turn([note], REPORT))
        record = self.agentic({"investigate": turn([], PLAN), "implement": turn([WRITE_A, WRITE_B], stuck)},
                              then=[meddle, later, self.RESUME])
        state = self.final(record)
        self.assertEqual("failed", state["status"])
        self.assertIn("at another commit; it was not changed", state["error"])
        self.assertNotIn("NOTE", "".join(record["published"].values()))

    def test_agentic_read_only_and_answered_by_investigation(self):
        answered = {**PLAN, "needs_changes": False}
        record = self.agentic({"investigate": turn([("git_history", {})], answered)}, "--read-only", check=None)
        self.assertEqual("reported", self.final(record)["status"])
        record = self.agentic({"investigate": turn([], answered)}, check=None)
        self.assertEqual("reported", self.final(record)["status"])

    def test_agentic_single_phase_and_unverified_candidate(self):
        record = self.agentic({"investigate": turn([], PLAN), "implement": turn([WRITE_A, WRITE_B], REPORT)},
                              "--mode", "eco")
        self.assertEqual(["implement"], list(self.final(record)["nodes"]))
        record = self.agentic({"investigate": turn([], PLAN), "implement": turn([WRITE_A], REPORT)}, check=None)
        self.assertTrue(self.final(record)["unpublished"])
        record = self.agentic({"investigate": turn([], PLAN), "implement": turn([], REPORT)}, check=None)
        self.assertIn("none were made", json.dumps(record["steps"]))

    def test_agentic_budgets_and_bad_results(self):
        mock = {"investigate": turn([], PLAN), "implement": turn([WRITE_A, WRITE_B], REPORT)}
        for extra, status in ((["--max-tokens", "5000"], "paused"), (["--max-calls", "1"], "paused")):
            with self.subTest(extra):
                record = self.agentic(mock, *extra)
                self.assertEqual(status, self.final(record)["status"], self.final(record)["error"])
                self.assertEqual({}, record["published"])
        record = self.agentic({"investigate": turn([], {"summary": 1}), "implement": mock["implement"]})
        self.assertEqual("paused", self.final(record)["status"])
        # A repeated identical call is interrupted by the loop detector.
        record = self.agentic({"investigate": turn([("list_files", {})] * 12, PLAN), "implement": mock["implement"]})
        self.assertFalse(record["tools"][0][9]["ok"])

    def test_agentic_interrupted_during_a_tool_resumes_from_the_saved_candidate(self):
        """A signal lands while a sandboxed command is running; the edits already made must survive."""
        sleeping = [WRITE_A, WRITE_B, ("run_command", {"argv": ["sleep", "4"]})]

        def stop(how):
            def step(command, repo, env, task):
                fixture = repo.parent / "mock.json"
                fixture.write_text(json.dumps({"investigate": turn([], PLAN), "implement": turn(sleeping, REPORT)}))
                args = [str(BINARY), "run", "--provider", "mock", "--mock", str(fixture), "--quiet", "--agent", "on",
                        "--verify", CHECK, "Set the new values"]
                process = subprocess.Popen(args, cwd=repo, env=env, stdout=subprocess.DEVNULL,
                                           stderr=subprocess.DEVNULL, start_new_session=True)
                deadline = time.monotonic() + 30
                overlays = lambda: list(Path(env["AUTOROUTER_HOME"]).glob("workspaces/*/fusion/*/agent-overlay.json"))
                while time.monotonic() < deadline and not (overlays() and "b.py" in overlays()[0].read_text()):
                    time.sleep(0.05)
                found = overlays()[0].parent.name
                time.sleep(0.5)
                os.killpg(process.pid, how)
                process.wait(timeout=60)
                status = json.loads(command(["status", "--task", found]).stdout)["status"]
                fixture.write_text(json.dumps({"investigate": turn([], PLAN), "implement": turn([], REPORT)}))
                done = command(["run", "--resume", found, "--retry-incomplete", "--mock", str(fixture), "--quiet"])
                output = json.loads(done.stdout)
                return {"before": status, "exit": done.returncode, "status": output["status"],
                        "error": output.get("error"), "attempts": [a["status"] for a in output["attempts"]]}
            return step

        for how, before in ((signal.SIGKILL, "running"), (signal.SIGINT, "paused")):
            with self.subTest(how.name):
                record = self.both([stop(how)], aborted=how == signal.SIGINT)
                self.assertEqual((before, "verified"), (record["steps"][0]["before"], record["steps"][0]["status"]),
                                 record["steps"])
                self.assertIn("+VALUE = 20", record["published"]["repo0"])

    def test_agentic_tools_through_the_official_client(self):
        """The production path: dynamic tools declared to the App Server and answered over its protocol."""
        calls = [("search", {"query": "VALUE"}), ("read_file", {"path": "a.py"}), WRITE_A, WRITE_B, RUN,
                 ("write_file", {"path": "test_values.py", "content": "pass\n"})]
        investigate = turn([("list_files", {})], PLAN)
        implement = turn(calls, REPORT)
        implement["calls"] += [{"tool": "list_files", "args": {}, "thread": "another"},
                               {"tool": "list_files", "args": {}, "namespace": "other"}]
        args = ["run", "--provider", "openai", "--quiet", "--agent", "on", "--verify", CHECK, "Set the new values"]
        record = self.both([args], codex={"investigate": investigate, "implement": implement})
        self.assertEqual("verified", self.final(record)["status"], record["steps"])
        answers = [e["answer"]["result"]["success"] for e in record["rpc"] if "answer" in e]
        self.assertEqual([True, True, True, True, True, True, False, False, False], answers)
        start = next(e["params"] for e in record["rpc"] if e.get("method") == "thread/start")
        self.assertEqual(10, len(start["dynamicTools"]))
        self.assertEqual([], start["environments"])

    def test_agentic_task_spanning_two_repositories(self):
        lib = ("write_file", {"repo": "lib", "path": "value.py", "content": "LIB = 2\n"})
        mock = {"investigate": turn([("read_file", {"repo": "lib", "path": "value.py"})], PLAN),
                "implement": turn([WRITE_A, WRITE_B, lib], REPORT)}
        record = self.agentic(mock, "--repo", "lib={base}/lib",
                              "--verify-in", "lib=python3 -c 'import value; assert value.LIB == 2'")
        self.assertEqual("verified", self.final(record)["status"], record["steps"])
        self.assertEqual({"repo0", "lib0"}, set(record["published"]))
        record = self.agentic(mock, "--repo", "lib={base}/lib",
                              "--verify-in", "lib=python3 -c 'import value; assert value.LIB == 3'")
        self.assertEqual({}, record["published"], "nothing is published unless every repository passes")


PLAN = {"summary": "Change both values", "plan": ["edit a.py", "edit b.py"], "needs_changes": True, "blockers": []}
REPORT = {"summary": "Changed the values", "findings": ["checked"], "blockers": [], "next_action": "Merge."}
WRITE_A = ("write_file", {"path": "a.py", "content": "VALUE = 10\n"})
WRITE_B = ("write_file", {"path": "b.py", "content": "VALUE = 20\n"})
RUN = ("run_command", {"argv": ["python3", "-m", "unittest", "-q"]})


def turn(calls, reply):
    return {"calls": [{"tool": tool, "args": args} for tool, args in calls], "reply": reply}


if __name__ == "__main__":
    unittest.main()
