"""V5.4: toolchains, disposable verification, dirty trees, publication, budgets, local-first, Claude roles."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import unittest
import venv
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import patch

from test_fusion_v53 import Base, FIXES, SCORE, acceptance, call, fixture

from autorouter import fusion_toolchain, fusion_workspace
from autorouter.fusion_agent import Workbench
from autorouter.fusion_git import Project, git, ref

VERIFY = "python3 -m unittest discover -s tests -q"


def status(path):
    return subprocess.run(["git", "-C", str(path), "status", "--porcelain"], capture_output=True, text=True).stdout


def branches(path):
    return subprocess.run(["git", "-C", str(path), "for-each-ref", "--format=%(refname)", "refs/heads/autorouter"],
                          capture_output=True, text=True).stdout.split()


def all_fixes():
    return [call("write_file", path=p, content=t) for p, t in FIXES.items()]


class Toolchains(Base):
    def bench_for(self, specs, directory="task", root=None):
        (self.work / directory).mkdir(exist_ok=True)
        root = root or self.app
        return Workbench({"main": Project(root, ref(root))}, self.work / directory, toolchains={"main": specs},
                         paths={"main": str(root)})

    def environment(self):
        """A virtualenv with a dependency and an editable install pointing at the original checkout."""
        path = self.work / "env"
        venv.create(path, symlinks=True, with_pip=False)
        site = next(path.glob("lib/python*/site-packages"))
        (site / "dependency.py").write_text("VALUE = 41\n")
        (site / "_editable.pth").write_text(str(self.app) + "\n")
        return path

    def test_refuses_homes_credentials_and_repositories(self):
        home = Path.home()
        for bad in ("/", str(home), str(home.parent), str(self.app), "/etc", str(self.work / "missing")):
            with self.assertRaises(ValueError, msg=bad):
                fusion_toolchain.directory_toolchain(bad)
        for name in (".ssh", ".codex", ".aws"):
            (self.work / name / "bin").mkdir(parents=True)
            with self.assertRaises(ValueError):
                fusion_toolchain.directory_toolchain(self.work / name / "bin")
        holder = self.work / "holder"
        holder.mkdir()
        (holder / "credentials.toml").write_text("x")
        with self.assertRaises(ValueError):
            fusion_toolchain.directory_toolchain(holder)
        link = self.work / "innocent"
        link.symlink_to(home)
        with self.assertRaises(ValueError):
            fusion_toolchain.directory_toolchain(link)

    def test_venv_dependencies_editable_remap_and_isolation(self):
        self.isolated()
        env = self.environment()
        self.assertEqual(fusion_toolchain.discover(self.work), [])
        private = self.work / "private.txt"
        private.write_text("secret")
        bench = self.bench_for([str(env)])
        bench.put("main", "ledger/marker.py", "CANDIDATE = True\n")
        code = ("import dependency, os, ledger.marker;"
                f"print(dependency.VALUE, ledger.marker.__file__, os.path.exists({str(private)!r}),"
                f" os.path.exists({str(self.app)!r}), os.path.exists(os.path.expanduser('~/.ssh')),"
                f" os.path.exists({str(Path.home() / '.codex')!r}))\n"
                f"try: open({str(env)!r} + '/x', 'w')\nexcept OSError: print('readonly')")
        result, output = bench.run(["python3", "-c", code], 60, self.work / "log")
        text = output.decode()
        self.assertTrue(result.passed, text)
        self.assertIn("41 /repo/ledger/marker.py False False False False", text)
        self.assertIn("readonly", text)

    def test_committed_credentials_never_reach_a_command(self):
        self.isolated()
        (self.app / "fake.txt").write_text("sk-ant-api03-" + "a" * 40)
        for args in (["add", "-A"], ["-c", "user.name=u", "-c", "user.email=u@localhost", "commit", "-qm", "k"]):
            subprocess.run(["git", "-C", str(self.app), *args], check=True)
        bench = self.bench_for([])
        result, output = bench.run(["python3", "-c", "import os; print(os.path.exists('fake.txt'))"], 30,
                                   self.work / "log")
        self.assertIn(b"False", output)
        self.assertEqual(bench.withheld, {"main/fake.txt"})

    def test_network_is_disabled(self):
        self.isolated()
        result, output = self.bench_for([str(self.environment())]).run(
            ["python3", "-c", "import socket; socket.create_connection(('1.1.1.1', 53), 2)"], 30, self.work / "log")
        self.assertFalse(result.passed, output)

    def test_writable_copy_is_disposable_and_acceptance_files_are_guarded(self):
        self.isolated()
        bench = self.bench_for([])
        bench.rules = []
        code = "import pathlib; pathlib.Path('out.txt').write_text('x'); pathlib.Path('build').mkdir()"
        self.assertTrue(bench.run(["python3", "-c", code], 30, self.work / "log", guard=True)[0].passed)
        self.assertFalse((self.app / "out.txt").exists())
        self.assertEqual(status(self.app), "")
        tamper = "open('tests/test_money.py', 'w').write('')"
        result, output = bench.run(["python3", "-c", tamper], 30, self.work / "log", guard=True)
        self.assertFalse(result.passed)
        self.assertIn(b"altered acceptance files", output)
        self.assertTrue(bench.run(["python3", "-c", "import ledger"], 30, self.work / "log")[0].passed)

    def test_cargo_builds_offline_without_exposing_cargo_home(self):
        self.isolated()
        try:
            found = fusion_toolchain.rust_toolchain()
        except ValueError:
            self.skipTest("No Rust toolchain")
        self.assertFalse(any(s.endswith(("credentials.toml", "/.cargo")) for s, _ in found.mounts))
        crate = self.work / "crate"
        acceptance.create(crate, {"Cargo.toml": '[package]\nname = "t"\nversion = "0.1.0"\nedition = "2021"\n',
                                  "Cargo.lock": 'version = 3\n\n[[package]]\nname = "t"\nversion = "0.1.0"\n',
                                  "src/lib.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn ok() {}\n}\n"})
        result, output = self.bench_for(["rust"], "cargo", crate).run(
            ["cargo", "test", "--offline"], 300, self.work / "log")
        self.assertTrue(result.passed, output.decode()[-2000:])
        self.assertFalse((crate / "target").exists())

    def test_profiles(self):
        env = self.environment()
        with patch.dict(os.environ, {"AUTOROUTER_HOME": str(self.work / "home")}):
            fusion_toolchain.save_profile("anc", [str(env)])
            self.assertEqual(fusion_toolchain.resolve(["anc"]).bins, [str(env / "bin")])
            fusion_toolchain.save_profile("anc", [])
            self.assertEqual(fusion_toolchain.profiles(), {})


class Workspaces(Base):
    def test_dirty_trees_need_an_explicit_choice_and_are_never_modified(self):
        (self.app / "ledger/money.py").write_text("DIRTY = 1\n")
        (self.app / "notes.txt").write_text("untracked\n")
        (self.app / ".env").write_text("KEY=1\n")
        index = (self.app / ".git/index").read_bytes()
        before = status(self.app)
        with self.assertRaisesRegex(ValueError, "--dirty snapshot"):
            fusion_workspace.pin("main", self.app, "ask", self.work / "s0")
        committed = fusion_workspace.pin("main", self.app, "committed", self.work / "s1")
        self.assertEqual(committed["base"], ref(self.app))
        shot = fusion_workspace.pin("main", self.app, "snapshot", self.work / "s2")
        project = Project(Path(shot["source"]), shot["base"])
        self.assertEqual(project.read("ledger/money.py")["text"], "DIRTY = 1\n")
        self.assertIn("notes.txt", project.entries)
        self.assertNotIn(".env", project.entries)
        self.assertEqual((status(self.app), (self.app / ".git/index").read_bytes()), (before, index))
        self.assertEqual(ref(self.app), shot["head"])

    def test_snapshot_task_runs_on_uncommitted_work(self):
        self.isolated()
        (self.app / "ledger/errors.py").write_text(FIXES["ledger/errors.py"])
        state = self.fusion(fixture(*[c for c in all_fixes() if c["args"]["path"] != "ledger/errors.py"]),
                            "--dirty", "snapshot", "--verify", VERIFY, "Continue")
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual(acceptance.grade(self.app, state["branch"], acceptance.CHECK)["behavior"], "pass")
        self.assertIn("ledger/errors.py", status(self.app))  # still the user's uncommitted file

    def test_registration_and_repository_specific_verification(self):
        self.isolated()
        env = {**self.env}
        run = lambda *a: subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "fusion-workspace", *a],
                                        cwd=self.app, env=env, capture_output=True, text=True, check=True)
        run("add-repo", "bench", str(self.bench))
        run("verify", "main", *VERIFY.split())
        run("verify", "bench", "python3", "-c", "'import score; assert score.score([]) == 0'")
        run("toolchain", "main", str(self.work / "home"))
        run("toolchain", "main")
        run("verify", "bench", "python3", "-c", "pass")
        shown = json.loads(run("show").stdout)
        self.assertEqual(len(shown["repositories"][1]["verify"]), 2)
        self.assertEqual([r["name"] for r in shown["repositories"]], ["main", "bench"])
        writes = all_fixes() + [call("write_file", repo="bench", path="score.py", content=SCORE)]
        state = self.fusion(fixture(*writes), "--workspace", "Continue")
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual([r["repository"] for r in state["verification"]], ["main", "bench", "bench"])
        # A failing check in either repository publishes nothing anywhere.
        shutil.rmtree(self.work / "home" / "workspaces", ignore_errors=True)
        for path in (self.app, self.bench):
            for name in branches(path):
                git(path, "update-ref", "-d", name)
        run("add-repo", "bench", str(self.bench))
        failing = self.fusion(fixture(*all_fixes(), call("write_file", repo="bench", path="score.py",
                                                         content="def score(r):\n    return 1\n")),
                              "--repo", f"bench={self.bench}", "--verify", VERIFY,
                              "--verify-in", "bench=python3 -c 'import score; assert score.score([]) == 0'", "Continue")
        self.assertEqual(failing["status"], "failed")
        self.assertEqual((branches(self.app), branches(self.bench)), ([], []))


class Publication(Base):
    def entries(self):
        out = []
        for name, path in (("main", self.app), ("bench", self.bench)):
            head = ref(path)
            store = self.work / ("stage-" + name)
            subprocess.run(["git", "clone", "-q", "--bare", str(path), str(store)], check=True)
            commit = git(store, "commit-tree", head + "^{tree}", "-p", head, "-m", "task").stdout.decode().strip()
            out.append({"name": name, "path": str(path), "staging": str(store), "commit": commit, "head": head})
        return out

    def test_failure_rolls_back_and_recovery_completes(self):
        entries = self.entries()
        journal = self.work / "journal.json"
        real = fusion_workspace.git
        def failing(path, *args, **kwargs):
            if args[:1] == ("update-ref",) and "--stdin" in args and str(path) == str(self.bench):
                raise RuntimeError("disk full")
            return real(path, *args, **kwargs)
        with patch.object(fusion_workspace, "git", failing), self.assertRaisesRegex(RuntimeError, "rolled back"):
            fusion_workspace.publish(journal, "t1", entries)
        self.assertEqual((branches(self.app), branches(self.bench)), ([], []))
        self.assertEqual(json.loads(journal.read_text())["status"], "rolled-back")
        # A crash after the first ref: recovery finishes the second.
        def crash(path, *args, **kwargs):
            if "--stdin" in args and str(path) == str(self.bench):
                raise KeyboardInterrupt
            return real(path, *args, **kwargs)
        with patch.object(fusion_workspace, "git", crash), self.assertRaises(KeyboardInterrupt):
            fusion_workspace.publish(journal, "t2", entries)
        self.assertEqual(json.loads(journal.read_text())["status"], "committing")
        fusion_workspace.recover(journal)
        self.assertEqual(len(branches(self.app) + branches(self.bench)), 2)
        self.assertEqual(fusion_workspace.rollback(journal)["status"], "rolled-back")

    def test_moved_head_or_foreign_branch_publishes_nothing(self):
        entries = self.entries()
        subprocess.run(["git", "-C", str(self.bench), "-c", "user.name=u", "-c", "user.email=u@localhost",
                        "commit", "-q", "--allow-empty", "-m", "user work"], check=True)
        with self.assertRaisesRegex(RuntimeError, "HEAD changed"):
            fusion_workspace.publish(self.work / "j.json", "t", entries)
        self.assertEqual(branches(self.app), [])


class Republication(Base):
    """A task that published, stopped and resumed must advance its own branch and nothing else."""
    branch = "refs/heads/autorouter/fusion/t"

    def entry(self, text, owned=None):
        head = ref(self.app)
        store = self.work / "stage"
        if not store.exists():
            subprocess.run(["git", "clone", "-q", "--bare", str(self.app), str(store)], check=True)
        blob = git(store, "hash-object", "-w", "--stdin", data=text.encode()).stdout.decode().strip()
        listing = git(store, "ls-tree", head).stdout + f"100644 blob {blob}\tresult.txt\n".encode()
        tree = git(store, "mktree", data=listing).stdout.decode().strip()
        commit = git(store, "commit-tree", tree, "-p", head, "-m", text).stdout.decode().strip()
        return [{"name": "main", "path": str(self.app), "staging": str(store), "commit": commit, "head": head,
                 "owned": owned}]

    def publish(self, text, owned=None, journal="j.json"):
        return fusion_workspace.publish(self.work / journal, "t", self.entry(text, owned))[1]["main"]

    def tip(self):
        return ref(self.app, self.branch)

    def descends(self, old):
        return git(self.app, "merge-base", "--is-ancestor", old, self.tip(), check=False).returncode == 0

    def user(self, *args):
        subprocess.run(["git", "-C", str(self.app), "-c", "user.name=u", "-c", "user.email=u@localhost", *args],
                       check=True, capture_output=True)

    def test_every_later_round_is_added_on_top(self):
        first = self.publish("one\n")
        second = self.publish("two\n", first)
        third = self.publish("three\n", second)
        self.assertEqual(third, self.tip())
        self.assertTrue(self.descends(first) and self.descends(second))
        self.assertEqual(git(self.app, "show", self.branch + ":result.txt").stdout, b"three\n")
        # Asking again with the same result changes nothing.
        self.assertEqual(self.publish("three\n", third), third)
        self.assertEqual(self.tip(), third)

    def test_changes_by_anyone_else_are_a_conflict(self):
        first = self.publish("one\n")
        self.user("checkout", "-q", "autorouter/fusion/t")
        self.user("commit", "-q", "--allow-empty", "-m", "review fix by the operator")
        self.user("checkout", "-q", "-")
        theirs = self.tip()
        for _ in range(2):
            with self.assertRaisesRegex(RuntimeError, "already has .* at another commit"):
                self.publish("two\n", first)
            self.assertEqual(self.tip(), theirs)

    def test_a_checked_out_branch_is_not_moved(self):
        first = self.publish("one\n")
        self.user("worktree", "add", "-q", str(self.work / "review"), "autorouter/fusion/t")
        with self.assertRaisesRegex(RuntimeError, "checked out"):
            self.publish("two\n", first)
        self.assertEqual(self.tip(), first)

    def test_a_deleted_branch_is_created_again(self):
        first = self.publish("one\n")
        self.user("branch", "-qD", "autorouter/fusion/t")
        second = self.publish("two\n", first)
        self.assertEqual(self.tip(), second)

    def test_a_kill_between_the_branch_and_the_checkpoint_is_recovered(self):
        # The checkpoint never learned what was published; the journal did.
        self.publish("one\n")
        second = self.publish("two\n")
        self.assertEqual(self.tip(), second)
        third = self.publish("three\n")
        self.assertTrue(self.descends(second))
        # Killed after the journal was written and before the branch moved.
        real = fusion_workspace.git

        def crash(path, *args, **kwargs):
            if "--stdin" in args and args[:1] == ("update-ref",):
                raise KeyboardInterrupt
            return real(path, *args, **kwargs)
        with patch.object(fusion_workspace, "git", crash), self.assertRaises(KeyboardInterrupt):
            self.publish("four\n")
        self.assertEqual(self.tip(), third)
        self.publish("five\n")
        self.assertTrue(self.descends(third))

    def test_a_failed_update_leaves_the_earlier_publication(self):
        first = self.publish("one\n")
        real = fusion_workspace.git

        def failing(path, *args, **kwargs):
            if "--stdin" in args and args[:1] == ("update-ref",):
                raise RuntimeError("disk full")
            return real(path, *args, **kwargs)
        with patch.object(fusion_workspace, "git", failing), self.assertRaisesRegex(RuntimeError, "rolled back"):
            self.publish("two\n", first)
        self.assertEqual(self.tip(), first)


class Budgets(Base):
    def test_profile_limits_and_research_authorization(self):
        data = fixture()
        data["investigate"]["reply"]["needs_changes"] = False
        for mode, limit in (("eco", 30_000), ("auto", 100_000), ("turbo", 200_000), ("deep", 300_000)):
            if mode == "eco":
                data["implement"] = {"calls": [], "reply": {"summary": "s", "findings": [], "blockers": [],
                                                            "next_action": ""}}
            state = self.fusion(data, "--mode", mode, f"Question {mode}")
            self.assertEqual(state["budget"]["limit"], limit, state.get("error"))
        refused = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--budget", "research", "x"],
                                 cwd=self.app, env=self.env, capture_output=True, text=True)
        self.assertIn("explicit --max-tokens", refused.stderr)

    def test_checkpoint_before_exceeding(self):
        state = self.fusion(fixture(*all_fixes()), "--max-tokens", "4000", "Continue")
        self.assertEqual(state["status"], "paused")
        self.assertIn("budget", state["error"].lower())
        self.assertLessEqual(state["budget"]["used"], 4000)


class ClaudeRoles(Base):
    def test_assignment_submission_and_independent_verification(self):
        self.isolated()
        state = self.fusion(fixture(*all_fixes()), "--claude", "security-review", "--verify", VERIFY, "Continue")
        self.assertEqual(state["status"], "paused")
        self.assertIn("/fusion-task", state["error"])
        self.assertEqual(state["nodes"]["claude-security-review"]["status"], "pending")
        self.assertEqual(branches(self.app), [])
        code = f"""
import json
from autorouter.fusion_mcp import Server
s = Server()
t = {{'task': '{state['id']}', 'node': 'claude-security-review'}}
spec = s.t_task_spec(t)
files = s.t_files({{**t, 'paths': ['ledger/core.py']}})
token = s.t_claim(t)['claim_token']
result = {{'summary': 'reviewed', 'findings': ['ok'], 'edits': [], 'blockers': []}}
try:
    s.t_submit({{**t, 'claim_token': token, 'result': {{**result, 'edits': [{{'repo': 'main', 'path': 'x.py', 'action': 'write', 'text': ''}}]}}}})
    refused = False
except ValueError:
    refused = True
s.t_submit({{**t, 'claim_token': token, 'result': result}})
verified = s.t_request_verification(t)
print(json.dumps([spec['role'], 'Unbalanced' in files['files'][0]['text'], refused, verified['status'], bool(verified['branch'])]))
"""
        out = subprocess.run([sys.executable, "-c", code], cwd=self.app, env=self.env, capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(json.loads(out.stdout), ["security-review", True, True, "verified", True])


class LocalModel(BaseHTTPRequestHandler):
    answer = {}

    def log_message(self, *args):
        pass

    def reply(self, data):
        raw = json.dumps(data).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        self.reply({"data": [{"id": "tiny"}]})

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.reply({"choices": [{"message": {"content": json.dumps(self.answer)}}],
                    "usage": {"prompt_tokens": 50, "completion_tokens": 20}})


def handoff(path, text):
    return {"summary": "s", "edits": [{"path": path, "action": "write", "text": text}], "findings": [],
            "evidence": [], "blockers": [], "next_action": "", "help_request": {"objective": "", "files": []}}


class LocalFirst(Base):
    def setUp(self):
        super().setUp()
        self.isolated()
        server = ThreadingHTTPServer(("127.0.0.1", 0), LocalModel)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        (self.work / "home").mkdir(parents=True)
        (self.work / "home" / "fusion-providers.json").write_text(
            json.dumps({"local": f"http://127.0.0.1:{server.server_port}/v1"}))

    def go(self, local_text):
        LocalModel.answer = handoff("ledger/money.py", local_text)
        return self.fusion({"work": handoff("ledger/money.py", FIXES["ledger/money.py"])}, "--local-first",
                           "--file", "ledger/money.py", "--verify",
                           "python3 -c 'from ledger.money import parse_amount as p; assert p(\"-0.50\") == -50'", "Fix")

    def test_verified_local_edit_uses_no_frontier_call(self):
        state = self.go(FIXES["ledger/money.py"])
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual([a["provider"] for a in state["attempts"]], ["local"])
        self.assertEqual(state["local_first_result"]["result"], "verified")

    def test_failed_local_edit_escalates_with_compact_diagnostics(self):
        state = self.go("def parse_amount(t):\n    return 0\n")
        self.assertEqual(state["status"], "verified", state.get("error"))
        self.assertEqual([a["provider"] for a in state["attempts"]], ["local", "mock"])
        self.assertEqual(state["local_first_result"]["result"], "escalated")
        self.assertGreater(state["attempts"][1]["prompt_parts_bytes"]["failed_local_attempt"], 10)


class Context(Base):
    def test_symbols_and_duplicate_reads(self):
        (self.work / "t").mkdir()
        bench = Workbench({"main": Project(self.app, ref(self.app))}, self.work / "t")
        found = bench.call("find_symbol", {"name": "Ledger"})[1]
        self.assertIn("ledger/core.py: Ledger", found)
        self.assertIn("class Ledger", bench.call("read_file", {"path": "ledger/core.py"})[1])
        self.assertIn("unchanged", bench.call("read_file", {"path": "ledger/core.py"})[1])
        self.assertIn("class Ledger", bench.call("read_file", {"path": "ledger/core.py"})[1])


if __name__ == "__main__":
    unittest.main()
