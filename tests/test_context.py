"""The context-first policy through the production binary, in an isolated HOME."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest

PROJECT = Path(__file__).resolve().parents[1]
# The candidate build, or an installed release when one is named.
BINARY = Path(os.environ.get("AUTOROUTER_TEST_BINARY") or PROJECT / "runtime/target/release/autorouter-runtime")
POLICY = (PROJECT / "runtime/core/src/context_policy.md").read_text()
sys.path.insert(0, str(PROJECT / "scripts"))
from fixture_guard import guarded  # noqa: E402

USER = "# My rules\n- keep this line\n"
SETTINGS = {"model": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mine"}]}]}}


@unittest.skipUnless(BINARY.is_file(), "build the runtime first")
class ContextPolicy(unittest.TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(guarded(".velocity-context-")))
        self.repo = self.home / "repo"
        (self.home / ".claude").mkdir()
        (self.home / ".codex").mkdir()
        self.repo.mkdir()
        (self.home / ".claude/CLAUDE.md").write_text(USER)
        (self.home / ".claude/settings.json").write_text(json.dumps(SETTINGS, indent=2) + "\n")
        self.env = {"HOME": str(self.home), "PATH": "/usr/bin:/bin", "AUTOROUTER_RELEASE": str(PROJECT)}
        git = ["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@invalid"]
        subprocess.run(["git", "init", "-q", self.repo], env=self.env, check=True)
        (self.repo / "a.py").write_text("VALUE = 1\n")
        subprocess.run([*git, "add", "-A"], check=True)
        subprocess.run([*git, "commit", "-qm", "base"], check=True)

    def run_(self, *args, stdin=None, code=0, **extra):
        done = subprocess.run([str(BINARY), *args], cwd=self.repo, env={**self.env, **extra},
                              input=stdin, capture_output=True, text=True, timeout=60)
        if code is not None:
            self.assertEqual(done.returncode, code, done.stderr)
        return done.stdout

    def context(self, *args, **options):
        return json.loads(self.run_("context", *args, **options))

    def files(self):
        return {str(p.relative_to(self.home)): p.read_text() for root in (".claude", ".codex")
                for p in (self.home / root).rglob("*") if p.is_file()}

    def test_install_is_idempotent_preserves_content_and_rolls_back(self):
        before = self.files()
        first = self.context("install")
        self.assertEqual(len(first["changed"]), 4)
        self.assertTrue((Path(first["backup"])).is_dir())
        installed = self.files()
        claude = installed[".claude/CLAUDE.md"]
        self.assertTrue(claude.startswith(USER))
        self.assertEqual(claude.count(POLICY), 1)
        self.assertEqual(installed[".codex/AGENTS.md"].count(POLICY), 1)
        settings = json.loads(installed[".claude/settings.json"])
        self.assertEqual(settings["hooks"]["Stop"], SETTINGS["hooks"]["Stop"])
        self.assertEqual(list(settings), ["model", "hooks"])
        self.assertEqual(self.context("install")["changed"], [])
        self.assertEqual(self.files(), installed)
        status = self.context("status")
        self.assertEqual([status["codex"]["policy"], status["claude_code"]["policy"]], ["current"] * 2)
        self.assertTrue(status["skill"] and status["compaction_hook"] and status["enabled"])
        self.assertTrue(self.context("audit")["ok"])
        self.context("uninstall")
        self.assertEqual(self.files(), before)

    def test_uninstall_keeps_an_empty_hooks_table(self):
        path = self.home / ".claude/settings.json"
        path.write_text(json.dumps({"hooks": {}, "model": "x"}, indent=2) + "\n")
        before = path.read_text()
        self.context("install")
        self.context("uninstall")
        self.assertEqual(path.read_text(), before)

    def test_override_file_wins_and_damage_changes_nothing(self):
        (self.home / ".codex/AGENTS.override.md").write_text("override\n")
        self.context("install")
        self.assertIn(POLICY, (self.home / ".codex/AGENTS.override.md").read_text())
        self.assertFalse((self.home / ".codex/AGENTS.md").exists())
        broken = (self.home / ".claude/CLAUDE.md").read_text().replace("<!-- /autorouter:context-policy -->", "")
        (self.home / ".claude/CLAUDE.md").write_text(broken)
        before = self.files()
        self.run_("context", "uninstall", code=1)
        self.assertEqual(self.files(), before)
        self.assertFalse(self.context("audit")["ok"])

    def test_refresh_replaces_a_stale_section_after_an_upgrade(self):
        self.context("install")
        path = self.home / ".codex/AGENTS.md"
        path.write_text(path.read_text().replace("policy v1 -->", "policy v0 -->"))
        self.assertEqual(self.context("status")["codex"]["policy"], "stale or damaged")
        self.context("refresh")
        self.assertEqual(self.context("status")["codex"]["policy"], "current")

    def test_off_persists_and_the_hook_is_bounded(self):
        kept = self.run_("context", "hook", "pre-compact", stdin="{}")
        self.assertIn("acceptance criteria", kept)
        self.assertLess(len(kept), 600)
        self.assertFalse(self.context("off")["enabled"])
        self.assertFalse(self.context("status")["enabled"])
        self.assertEqual(self.run_("context", "hook", "pre-compact", stdin="{}"), "")
        self.context("on")
        self.assertFalse(self.context("status", AUTOROUTER_CONTEXT="0")["enabled"])

    def task(self, goal, *extra):
        (self.home / "mock.json").write_text(json.dumps({"work": {
            "summary": "done", "edits": [], "findings": [], "evidence": [], "blockers": [], "handoff": ""}}))
        out = self.run_("run", goal, "--provider", "mock", "--mock", str(self.home / "mock.json"),
                        "--read-only", "--quiet", *extra, code=None)
        return json.loads(out)["id"]

    def test_provider_turns_carry_the_policy_once_and_depth_follows_the_task(self):
        simple = self.context("inspect", self.task("List the files"))
        self.assertEqual(simple["policy"]["depth"], "quick")
        hard = self.context("inspect", self.task("Explain the deadlock risk in a.py"))
        self.assertEqual(hard["policy"], {"version": 1, "depth": "deep"})
        for receipt in (simple, hard):
            self.assertTrue(receipt["turns"])
            # The mock provider reads no instruction file, so the runtime supplies the text.
            self.assertGreater(receipt["turns"][0]["context"]["policy_bytes"], len(POLICY))

    def test_disabled_tasks_record_and_send_nothing(self):
        self.context("off")
        receipt = self.context("inspect", self.task("Explain the deadlock risk in a.py"))
        self.assertIsNone(receipt["policy"])
        self.assertEqual(receipt["turns"][0]["context"]["policy_bytes"], 0)

    def test_claude_roles_get_the_text_only_when_their_file_lacks_it(self):
        (self.home / "agent.json").write_text(json.dumps({"investigate": {"calls": [], "reply": {
            "summary": "s", "plan": [], "needs_changes": True, "blockers": []}}}))
        out = self.run_("run", "Change a.py", "--provider", "mock", "--mock", str(self.home / "agent.json"),
                        "--agent", "on", "--verify", "true", "--claude", "architecture", "--quiet", code=None)
        task = json.loads(out)["id"]

        def spec(reassign):
            if reassign:
                self.run_("handoff", "anthropic", task, "--node", "claude-architecture", "--reassign")
            def call(ident, name, **arguments):
                return {"jsonrpc": "2.0", "id": ident, "method": "tools/call", "params": {
                    "name": name, "arguments": {"task": task, "node": "claude-architecture", **arguments}}}
            messages = [call(1, "fusion_claim"), call(2, "fusion_task_spec")]
            replies = self.run_("fusion-mcp", stdin="".join(json.dumps(m) + "\n" for m in messages))
            last = json.loads(replies.splitlines()[-1])["result"]["content"][0]["text"]
            return json.loads(last).get("context_policy")
        self.assertEqual(spec(False)["text"], POLICY)
        self.context("install")
        self.assertEqual(spec(True), {"version": 1, "loaded_from": "your user-level CLAUDE.md"})
        self.context("off")
        self.assertIsNone(spec(True))

    def test_verified_work_is_saved_only_into_a_granted_vault(self):
        vault = self.home / "vault"
        vault.mkdir()

        def verified():
            (self.home / "agent.json").write_text(json.dumps({
                "investigate": {"calls": [], "reply": {"summary": "s", "plan": [], "needs_changes": True,
                                                       "blockers": []}},
                "implement": {"calls": [{"tool": "write_file", "args": {"path": "a.py", "content": "VALUE = 2\n"}}],
                              "reply": {"summary": "s", "findings": [], "blockers": [], "next_action": "Merge."}}}))
            out = self.run_("run", "Change the value and keep the migration consistent", "--provider", "mock",
                            "--mock", str(self.home / "agent.json"), "--agent", "on", "--verify", "true", "--quiet")
            return json.loads(out)
        self.assertEqual(verified()["status"], "verified")
        self.assertEqual(list(vault.iterdir()), [])
        self.run_("workspace", "--target", "codex", "--write", "--vault", str(vault))
        task = verified()["id"]
        self.assertEqual([p.name.startswith(f"Fusion-{task}") for p in vault.glob("*.md")], [True])

    def retrieved(self, repo=None):
        """Bytes of project memory in the prompt of a new deep task."""
        time.sleep(2.1)  # the note index counts as fresh for two seconds
        here, self.repo = self.repo, repo or self.repo
        try:
            task = self.task("Explain the migration risks of the value")
            return self.context("inspect", task)["turns"][0]["context"]["memory_bytes"]
        finally:
            self.repo = here

    def commit(self, repo, message):
        subprocess.run(["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@invalid",
                        "commit", "-q", "--allow-empty", "-m", message], env=self.env, check=True)

    def head(self):
        return subprocess.check_output(["git", "-C", str(self.repo), "rev-parse", "HEAD"], text=True).strip()

    def test_memory_is_bound_to_its_project_and_revision_and_filtered(self):
        vault = self.home / "vault"
        vault.mkdir()
        self.run_("workspace", "--target", "codex", "--write", "--vault", str(vault))
        note = vault / "Fusion-note.md"
        text = f"---\ngit_revision: {self.head()}\n---\n# The migration of the value\n"
        note.write_text(text)
        empty = len("[]")
        self.assertGreater(self.retrieved(), empty)

        other = self.home / "other"
        other.mkdir()
        subprocess.run(["git", "init", "-q", other], env=self.env, check=True)
        self.commit(other, "base")
        self.assertEqual(self.retrieved(other), empty, "another project received the notes")
        original, self.repo = self.repo, other
        try:
            self.run_("workspace", "--target", "codex", "--write", "--vault", str(vault))
        finally:
            self.repo = original
        self.assertEqual(self.retrieved(other), empty, "a shared vault exposed another project's notes")

        note.write_text(text + "password: not-a-real-one\n")
        self.assertEqual(self.retrieved(), empty, "a credential-like note was retrieved")

        note.write_text(text)
        self.commit(self.repo, "next")
        self.assertGreater(self.retrieved(), empty, "history is offered, labelled, after a commit")

    def test_audit_reports_abandoned_notes_and_credential_like_instructions(self):
        vault = self.home / "vault"
        vault.mkdir()
        self.run_("workspace", "--target", "codex", "--write", "--vault", str(vault))
        self.context("install")
        base = self.head()
        self.commit(self.repo, "abandoned")
        (vault / "Fusion-old.md").write_text(f"---\ngit_revision: {self.head()}\n---\n")
        subprocess.run(["git", "-C", str(self.repo), "reset", "-q", "--hard", base], check=True)
        (self.repo / "AGENTS.md").write_text("api_key = not-a-real-one\n")
        issues = self.context("audit")["findings"]
        self.assertEqual(sorted(i["issue"] for i in issues),
                         ["credential-like text", "recorded on a revision that is not in HEAD"])


if __name__ == "__main__":
    unittest.main()
