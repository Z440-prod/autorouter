"""The native administration commands against the Python implementation they replace."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

PROJECT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("AUTOROUTER_TEST_BINARY") or PROJECT / "runtime/target/release/autorouter-runtime")
sys.path.insert(0, str(PROJECT / "scripts"))
from fixture_guard import guarded  # noqa: E402

CLAUDE = """#!/bin/sh
echo "$@" >> "$HOME/claude.log"
case "$*" in "mcp get fusion") [ -f "$HOME/registered" ] && echo "fusion: registered" && exit 0; exit 1;;
  "mcp add "*) touch "$HOME/registered";; "mcp remove "*) rm -f "$HOME/registered";; "--version") echo 2.0.0;; esac
"""
CODEX = """#!/bin/sh
echo "$@" >> "$HOME/codex.log"
case "$*" in "login status") echo "Logged in using ChatGPT";; "mcp list --json") echo "[]";; esac
"""


@unittest.skipUnless(BINARY.is_file(), "build the runtime first")
class NativeOperations(unittest.TestCase):
    def side(self, native):
        """One isolated HOME with a repository, served by either implementation."""
        base = Path(self.enterContext(guarded(".velocity-ops-")))
        repo, tools, release = base / "repo", base / "bin", base / "release"
        for directory in (repo, tools):
            directory.mkdir()
        release.mkdir()
        # The compatibility dispatcher refuses some commands without the optional legacy build.
        (base / ".local/lib/autorouter").mkdir(parents=True)
        (base / ".local/lib/autorouter/codex").write_text("")
        (release / "src").symlink_to(PROJECT / "src")
        for name, body in (("claude", CLAUDE), ("codex", CODEX), ("autorouter", "#!/bin/sh\n")):
            (tools / name).write_text(body)
            (tools / name).chmod(0o755)
        # Both implementations must report the same interpreter, whatever /usr/bin holds.
        (tools / "python3").symlink_to(sys.executable)
        env = {"HOME": str(base), "PATH": f"{tools}:/usr/bin:/bin", "AUTOROUTER_RELEASE": str(release),
               "AUTOROUTER_NATIVE_PROVIDERS": "1", "AUTOROUTER_OFFICIAL_CODEX": str(tools / "codex"),
               "AUTOROUTER_CONTEXT": "0",  # the compatibility implementation has no policy
               "PYTHONPATH": str(PROJECT / "src"), "XDG_CONFIG_HOME": str(base / ".config")}
        subprocess.run(["git", "init", "-q", repo], env=env, check=True)

        def run(*args, cwd=repo, stdin=None, engine=None):
            if native:
                argv = [str(BINARY), *args]
                current = {**env, "AUTOROUTER_VELOCITY_CODEX": str(engine or tools / "codex")}
            else:
                entry = "cli" if args[:1] == ("admin",) else "native"
                argv = [sys.executable, "-m", f"autorouter.{entry}", *(args[1:] if entry == "cli" else args)]
                current = env
            done = subprocess.run(argv, cwd=cwd, env=current, input=stdin, capture_output=True,
                                  text=True, timeout=120)
            return done.returncode, done.stdout.replace(str(base), "BASE"), done.stderr
        return base, repo, run

    def setUp(self):
        self.python = self.side(False)
        self.native = self.side(True)

    def same(self, *args, parse=True, **options):
        results = []
        for base, _, run in (self.python, self.native):
            local = [a.replace("BASE", str(base)) for a in args]
            code, out, err = run(*local, **options)
            if parse and out.strip():
                out = json.loads(out)
                if isinstance(out, dict):
                    out.pop("elapsed_ms", None)
            results.append((code != 0, out))
        self.assertEqual(results[0], results[1], args)
        return results[1][1]

    def test_provider_status_and_connections(self):
        self.same("providers")
        self.same("status")
        self.same("disconnect", "openai")
        self.assertIn("disconnected", self.same("providers")["openai"]["error"])
        self.same("connect", "openai")
        self.same("disconnect", "openai", "--logout")
        python = json.loads(self.python[2]("doctor")[1])["checks"]
        code, out, _ = self.native[2]("doctor")
        native = json.loads(out)["checks"]
        self.assertNotEqual(code, 0)
        self.assertEqual(native.pop("velocity")["workspaceSandbox"], "failed")
        self.assertEqual(native, python)

    def test_doctor_executes_in_workspace_through_a_symlinked_engine(self):
        engine = Path.home() / ".local/lib/autorouter/runtime-codex-0.177.4/bin/codex"
        if not engine.is_file():
            self.skipTest("needs the installed pinned Codex engine")
        base, _, run = self.native
        alias = base / "engine-link"
        alias.symlink_to(engine)
        code, out, err = run("doctor", engine=alias)
        self.assertEqual(code, 0, err)
        probe = json.loads(out)["checks"]["velocity"]
        self.assertEqual(probe["workspaceSandbox"], "ok")
        self.assertEqual(probe["engine"], str(engine.resolve()))
        self.assertEqual(probe["cwd"], "BASE/repo")

    def test_toolchains_speed_markers_and_artifacts(self):
        for base, repo, _ in (self.python, self.native):
            (base / "tools/bin").mkdir(parents=True)
        self.same("toolchain", "list")
        self.same("toolchain", "suggest")
        self.same("toolchain", "check", "BASE/tools")
        self.same("toolchain", "save", "mine", "BASE/tools", "none")
        self.same("toolchain", "remove", "mine")
        self.same("toolchain", "save", "rust", "BASE/tools", parse=False)
        forecast = {"interactive": True, "residency_allowed": True, "supported": ["fast"],
                    "remaining_budget": 5, "premium_upper_bound": {"fast": 1}, "tool_seconds": 1,
                    "model_seconds": {"standard": 20, "fast": 8}, "previous": "fast"}
        for base, repo, _ in (self.python, self.native):
            (repo / "forecast.json").write_text(json.dumps(forecast))
        self.assertEqual(self.same("speed", "--forecast", "forecast.json")["tier"], "fast")
        for args in (("routing", "off"), ("routing", "status"), ("code-mode", "on"),
                     ("update", "auto-activate", "on")):
            self.same(*args, parse=False)
        self.same("artifacts", "status")
        self.same("capabilities")
        self.same("local", "status")
        self.same("local", "configure", "threads=4", "context=4096")

    def test_claude_setup(self):
        for action in ("status", "install", "status", "install", "uninstall"):
            self.same("claude", action, parse=action == "status")
        for base, _, _ in (self.python, self.native):
            self.assertFalse((base / ".claude/skills/fusion-task").exists())
        logs = [(base / "claude.log").read_text().replace(str(base), "BASE")
                for base, _, _ in (self.python, self.native)]
        self.assertEqual(*logs)

    def test_admin_memory(self):
        for base, _, _ in (self.python, self.native):
            vault = base / "Documents/AutoRouter-Brain"
            vault.mkdir(parents=True)
            (vault / "note.md").write_text("# Decision\nThe runtime is native.\n")
        self.same("admin", "memory", "reindex")
        self.assertEqual(self.same("admin", "memory", "search", "native")[0]["path"], "note.md")
        self.same("admin", "memory", "inspect", "note.md", parse=False)

    def test_workspace_grant_project_server_and_receipt(self):
        for base, _, _ in (self.python, self.native):
            (base / "vault").mkdir()
            (base / "vault/note.md").write_text("# Design\nSessions are durable.\n")
        self.same("workspace", "--target", "codex", "--write", "--vault", "BASE/vault", parse=False)
        calls = [("diagnostics", {}), ("model_catalog", {}), ("recommend_route", {"stage": "analysis"}),
                 ("knowledge_search", {"query": "durable"}), ("memory_status", {}),
                 ("checkpoint_save", {"task": "t1", "stage": "analysis", "summary": "noted"}),
                 ("checkpoint_get", {"task": "t1"}), ("skill_list", {}), ("checkpoint_get", {"task": "no"})]
        messages = [{"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}},
                    {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}]
        messages += [{"jsonrpc": "2.0", "id": i + 2, "method": "tools/call",
                      "params": {"name": name, "arguments": args}} for i, (name, args) in enumerate(calls)]
        stdin = "".join(json.dumps(m) + "\n" for m in messages) + "nonsense\n"
        replies = []
        for _, _, run in (self.python, self.native):
            code, out, err = run("serve", "--target", "codex", stdin=stdin)
            self.assertEqual(code, 0, err)
            parsed = [json.loads(line) for line in out.splitlines()]
            for reply in parsed:
                tools = reply.get("result", {}).get("tools")
                if tools:
                    tools.sort(key=lambda t: t["name"])
                for item in reply.get("result", {}).get("content", []):
                    if item["text"].startswith(("{", "[")):
                        item["text"] = json.loads(item["text"])
                reply.get("result", {}).get("serverInfo", {}).pop("version", None)
            replies.append(parsed)
        self.assertEqual(*replies)
        self.same("session-context", "--target", "codex", parse=False)
        hosts = self.same("hosts")
        self.assertIn("codex", hosts["hosts"])

        # A finished offline task, published as a note by each implementation.
        receipts = []
        for base, repo, run in (self.python, self.native):
            git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@invalid"]
            (repo / "a.txt").write_text("old\n")
            subprocess.run([*git, "add", "-A"], check=True)
            subprocess.run([*git, "commit", "-qm", "base"], check=True)
            (base / "mock.json").write_text(json.dumps({"work": {
                "summary": "done é", "edits": [], "findings": ["naïve"], "evidence": [],
                "blockers": [], "handoff": ""}}))
            code, out, err = run("run", "Explain a.txt", "--provider", "mock", "--mock",
                                 str(base / "mock.json"), "--read-only", "--quiet")
            self.assertTrue(out.strip(), err)
            task = json.loads(out)["id"]
            code, out, err = run("remember", task)
            self.assertEqual(code, 0, err)
            receipt = json.loads(out)
            note = (base / "vault" / receipt["path"]).read_text()
            receipts.append(json.loads(note.split("```json\n")[1].split("\n```")[0]).keys())
            again = json.loads(run("remember", task)[1])
            self.assertEqual(again, receipt)
        self.assertEqual(*receipts)

    def test_shared_vault_keeps_record_scope_when_context_is_off(self):
        messages = [{"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}},
                    {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                        "name": "knowledge_search", "arguments": {"query": "tenantprobe"}}}]
        stdin = "".join(json.dumps(message) + "\n" for message in messages)
        for base, first, run in (self.python, self.native):
            second = base / "other"
            vault = base / "vault"
            vault.mkdir()
            subprocess.run(["git", "init", "-q", second], check=True)
            for repo in (first, second):
                git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@invalid"]
                subprocess.run([*git, "commit", "-qm", repo.name, "--allow-empty"], check=True)
                revision = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
                (vault / f"{repo.name}.md").write_text(
                    f"---\nautorouter_record: 1\nproject: {revision}\ngit_revision: {revision}\n---\n"
                    "tenantprobe is project knowledge\n")
                code, _, err = run("workspace", "--target", "codex", "--vault", str(vault), cwd=repo)
                self.assertEqual(code, 0, err)
            (vault / "shared.md").write_text("tenantprobe is shared knowledge\n")
            for repo in (first, second):
                code, out, err = run("serve", "--target", "codex", cwd=repo, stdin=stdin)
                self.assertEqual(code, 0, err)
                content = json.loads(out.splitlines()[1])["result"]["content"][0]["text"]
                self.assertEqual({row["path"] for row in json.loads(content)}, {f"{repo.name}.md", "shared.md"})

    def test_an_abandoned_claim_is_recovered_only_by_the_operator(self):
        base, repo, run = self.native
        git = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@invalid"]
        (repo / "a.py").write_text("VALUE = 1\n")
        subprocess.run([*git, "add", "-A"], check=True)
        subprocess.run([*git, "commit", "-qm", "base"], check=True)
        (base / "mock.json").write_text(json.dumps({"investigate": {"calls": [], "reply": {
            "summary": "s", "plan": [], "needs_changes": True, "blockers": []}}}))
        _, out, err = run("run", "Change a.py", "--provider", "mock", "--mock", str(base / "mock.json"),
                          "--agent", "on", "--verify", "true", "--claude", "architecture", "--quiet")
        self.assertTrue(out.strip(), err)
        task = json.loads(out)["id"]

        def claim():
            message = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": "fusion_claim", "arguments": {"task": task, "node": "claude-architecture"}}}
            return json.loads(run("fusion-mcp", stdin=json.dumps(message) + "\n")[1])["result"]["isError"]
        self.assertFalse(claim())
        self.assertTrue(claim(), "a second session must not take a held claim")
        code, out, err = run("handoff", "anthropic", task, "--node", "claude-architecture", "--reassign")
        self.assertEqual(code, 0, err)
        self.assertFalse(claim())

    def test_release_check_reports_without_building(self):
        base, repo, run = self.native
        metadata = base / "latest.json"
        metadata.write_text(json.dumps({
            "tag_name": "rust-v999.0.0", "prerelease": False, "draft": False,
            "html_url": "https://github.com/openai/codex/releases/tag/rust-v999.0.0"}))
        (base / "bin/codex").write_text("#!/bin/sh\necho codex-cli 0.177.4\n")
        env = {"HOME": str(base), "PATH": "/usr/bin:/bin", "AUTOROUTER_RELEASE_API": f"file://{metadata}",
               "AUTOROUTER_VELOCITY_CODEX": str(base / "bin/codex")}
        done = subprocess.run([str(BINARY), "update", "automatic"], env=env, capture_output=True,
                              text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("999.0.0 is available", done.stdout)
        self.assertFalse((base / ".local/share/autorouter-build").exists())


if __name__ == "__main__":
    unittest.main()
