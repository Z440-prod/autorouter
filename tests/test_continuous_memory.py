"""Dependency-aware project memory through the production binary, in an isolated HOME."""
import json
from pathlib import Path
import subprocess
import time
import unittest

import test_context as base

OLD_RELEASE = Path.home() / ".local/lib/autorouter/releases/fusion-c2a6574/bin/autorouter-runtime"
GOAL = "Change the value and keep the migration consistent"


@unittest.skipUnless(base.BINARY.is_file(), "build the runtime first")
class ContinuousMemory(unittest.TestCase):
    run_ = base.ContextPolicy.run_
    context = base.ContextPolicy.context
    task = base.ContextPolicy.task

    def setUp(self):
        base.ContextPolicy.setUp(self)
        (self.repo / "pyproject.toml").write_text('[project]\nname = "x"\nversion = "1"\n')
        self.commit("manifest")
        self.vault = self.home / "vault"
        self.vault.mkdir()
        self.grant(self.repo)

    def git(self, *args, repo=None):
        return subprocess.check_output(["git", "-C", str(repo or self.repo), "-c", "user.name=t",
                                        "-c", "user.email=t@invalid", *args],
                                       env=self.env, text=True).strip()

    def commit(self, message, repo=None):
        self.git("add", "-A", repo=repo)
        self.git("commit", "-q", "--allow-empty", "-m", message, repo=repo)

    def grant(self, repo):
        here, self.repo = self.repo, repo
        self.run_("workspace", "--target", "codex", "--write", "--vault", str(self.vault))
        self.repo = here

    def search(self, query="migration value", repo=None):
        """What the knowledge tool a worker calls returns, by note name."""
        time.sleep(2.1)  # the note index counts as fresh for two seconds
        here, self.repo = self.repo, repo or self.repo
        lines = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
                 {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                  "params": {"name": "knowledge_search", "arguments": {"query": query}}}]
        try:
            out = self.run_("serve", "--target", "codex",
                            stdin="".join(json.dumps(m) + "\n" for m in lines))
        finally:
            self.repo = here
        reply = json.loads(out.splitlines()[-1])["result"]
        return {n["path"]: n for n in json.loads(reply["content"][0]["text"])}

    def learn(self, value=2, goal=GOAL):
        (self.home / "agent.json").write_text(json.dumps({
            "investigate": {"calls": [{"tool": "read_file", "args": {"path": "a.py"}}],
                            "reply": {"summary": "s", "plan": [], "needs_changes": True, "blockers": []}},
            "implement": {"calls": [{"tool": "write_file",
                                     "args": {"path": "a.py", "content": f"VALUE = {value}\n"}}],
                          "reply": {"summary": "Changed the migration value.",
                                    "findings": ["VALUE is defined in a.py"], "blockers": [],
                                    "next_action": "Merge."}}}))
        done = json.loads(self.run_("run", goal, "--provider", "mock", "--mock",
                                    str(self.home / "agent.json"), "--agent", "on",
                                    "--verify", "true", "--quiet"))
        self.assertEqual(done["status"], "verified")
        return max(self.vault.glob("Fusion-*.md"), key=lambda p: p.stat().st_mtime_ns)

    def state(self, name):
        note = self.search()[name]
        return note["state"], note["reason"]

    def test_a_verified_record_lasts_exactly_as_long_as_its_dependencies(self):
        note = self.learn()
        text = note.read_text()
        for field in ("autorouter_record: 1", "class: finding", "project: ", "status: verified",
                      "created: 20", "verified: 20", " a.py\n", " pyproject.toml\n",
                      "VALUE is defined in a.py", "Verified by"):
            self.assertIn(field, text)
        # The result is not merged yet: the checkout does not contain what the record describes.
        self.assertEqual(self.state(note.name), ("revalidation-required", "a.py changed"))
        result = text.split("git_revision: ")[1].split()[0]
        self.git("merge", "-q", "--ff-only", result)
        self.assertEqual(self.state(note.name)[0], "verified")

        (self.repo / "unrelated.py").write_text("x = 1\n")
        self.commit("unrelated")
        self.assertEqual(self.state(note.name)[0], "verified")

        main = self.git("rev-parse", "--abbrev-ref", "HEAD")
        self.git("checkout", "-q", "-b", "side", "HEAD~1")
        (self.repo / "side.py").write_text("y = 1\n")
        self.commit("side")
        self.git("checkout", "-q", main)
        self.git("merge", "-q", "--no-ff", "-m", "merge", "side")
        self.assertEqual(self.state(note.name)[0], "verified")

        root = self.git("rev-list", "--max-parents=0", "HEAD")
        self.git("reset", "-q", "--soft", root)
        self.git("commit", "-q", "-m", "squashed")
        self.assertEqual(self.state(note.name)[0], "verified")
        self.assertGreater(self.retrieved_bytes(), len("[]"))

        (self.repo / "a.py").write_text("VALUE = 9\n")
        self.assertEqual(self.state(note.name), ("revalidation-required", "a.py changed"))
        self.git("checkout", "--", "a.py")
        self.assertEqual(self.state(note.name)[0], "verified")

        (self.repo / "pyproject.toml").write_text('[project]\nname = "x"\nversion = "2"\n')
        self.commit("dependency bump")
        self.assertEqual(self.state(note.name), ("revalidation-required", "pyproject.toml changed"))
        self.git("revert", "-n", "HEAD")
        self.commit("back")
        self.git("mv", "a.py", "renamed.py")
        self.assertEqual(self.state(note.name), ("revalidation-required", "a.py is gone"))

    def retrieved_bytes(self):
        time.sleep(2.1)
        task = self.task("Explain the migration risks of the value")
        return self.context("inspect", task)["turns"][0]["context"]["memory_bytes"]

    def test_equivalent_records_merge_and_newer_ones_supersede(self):
        base = self.git("rev-parse", "HEAD")
        first = self.learn()
        created = first.read_text().split("verified: ")[1].split()[0]
        time.sleep(1.1)
        again = self.learn()
        self.assertEqual([p.name for p in self.vault.glob("*.md")], [first.name])
        self.assertEqual(again, first)
        self.assertNotEqual(first.read_text().split("verified: ")[1].split()[0], created)

        newer = self.learn(value=3)
        self.assertEqual(len(list(self.vault.glob("*.md"))), 2)
        self.assertIn(f"supersedes: {first.name}", newer.read_text())
        self.assertEqual(self.git("rev-parse", "HEAD"), base)
        notes = self.search()
        self.assertEqual(notes[first.name]["state"], "superseded")
        self.assertNotEqual(notes[newer.name]["state"], "superseded")

    def write(self, name, fields, body="# The migration of the value\n"):
        front = "".join(f"{line}\n" for line in fields)
        (self.vault / name).write_text(f"---\n{front}---\n{body}" if fields else body)

    def record(self, name, kind, *extra):
        head = self.git("rev-parse", "HEAD")
        project = self.git("rev-list", "--max-parents=0", "HEAD")
        self.write(name, ["autorouter_record: 1", f"class: {kind}", f"project: {project}",
                          f"git_revision: {head}", "status: verified", *extra])

    def test_each_class_and_incomplete_provenance_is_labelled_honestly(self):
        self.record("benchmark.md", "benchmark")
        self.record("preference.md", "preference")
        self.record("hypothesis.md", "hypothesis")
        self.record("decision.md", "decision")
        self.assertEqual({n: v["state"] for n, v in self.search().items()},
                         {"preference.md": "verified", "benchmark.md": "historical",
                          "decision.md": "historical", "hypothesis.md": "revalidation-required"})
        for path in self.vault.glob("*.md"):
            path.unlink()

        head = self.git("rev-parse", "HEAD")
        self.write("plain.md", [])
        self.write("legacy.md", [f"git_revision: {head}"])
        self.record("unknown.md", "finding", "partial: true")
        (self.home / "outside").write_text("x")
        (self.repo / ".env").write_text("TOKEN=1\n")
        zero = "0" * 64
        self.record("traversal.md", "finding", f"depends: {zero} ../outside")
        self.record("env.md", "bugfix", f"depends: {zero} .env")
        found = self.search()
        self.assertNotIn("verified", [n["state"] for n in found.values() if n["path"] != "preference.md"])
        for name in ("traversal.md", "env.md"):
            self.assertIn("cannot be checked", found[name]["reason"] if name in found else
                          self.search(name.split(".")[0] + " migration")[name]["reason"])

    def test_a_replaced_decision_stays_out_of_prompts(self):
        self.record("old.md", "decision")
        self.record("new.md", "decision", "supersedes: old.md")
        found = self.search()
        self.assertEqual(found["old.md"]["state"], "superseded")
        self.assertEqual(found["new.md"]["state"], "historical")
        (self.vault / "new.md").unlink()
        only_old = self.retrieved_bytes()
        self.record("new.md", "hypothesis", "supersedes: old.md")
        self.assertNotEqual(self.search()["old.md"]["state"], "superseded",
                            "a hypothesis replaced a decision")
        self.assertGreater(only_old, len("[]"))

    def test_records_stay_with_their_project_even_in_a_shared_vault(self):
        note = self.learn()
        other = self.home / "other"
        other.mkdir()
        self.git("init", "-q", repo=other)
        (other / "a.py").write_text("VALUE = 2\n")
        self.commit("another history", repo=other)
        self.grant(other)
        self.assertNotIn(note.name, self.search(repo=other))
        # An older note bound to this repository's commit does not travel either.
        self.write("legacy.md", [f"git_revision: {self.git('rev-parse', 'HEAD')}"])
        self.assertNotIn("legacy.md", self.search(repo=other))

    @unittest.skipUnless(OLD_RELEASE.is_file(), "the previous release is not installed")
    def test_an_index_and_note_written_by_the_previous_release_still_work(self):
        head = self.git("rev-parse", "HEAD")
        self.write("legacy.md", [f"git_revision: {head}"])
        request = json.dumps({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                              "params": {}}) + "\n"
        request += json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                              "params": {"name": "knowledge_search",
                                         "arguments": {"query": "migration"}}}) + "\n"
        old = subprocess.run([str(OLD_RELEASE), "serve", "--target", "codex"], cwd=self.repo,
                             env={**self.env, "AUTOROUTER_RELEASE": str(OLD_RELEASE.parents[1])},
                             input=request, capture_output=True, text=True, timeout=60)
        self.assertIn("legacy.md", old.stdout)
        self.commit("later")
        self.assertEqual(self.state("legacy.md")[0], "revalidation-required")

    def test_a_large_vault_is_searched_quickly_and_within_budget(self):
        self.learn()
        for index in range(500):
            self.record(f"n{index}.md", "finding", "partial: true")
        self.search()
        start = time.monotonic()
        found = self.search()
        self.assertLess(time.monotonic() - start - 2.1, 1.5)
        self.assertLessEqual(len(json.dumps(list(found.values()))), 4 * 900)


if __name__ == "__main__":
    unittest.main()
