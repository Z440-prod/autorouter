"""Offline tests for Fusion trust boundaries, recovery and orchestration."""

from contextlib import closing, redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import shutil
import tempfile
import threading
import unittest
from unittest.mock import patch

from autorouter import fusion_cli, providers
from autorouter.fusion import Run, task_path, totals
from autorouter.fusion_git import Project, git, path_name, ref, verify
from autorouter.fusion_protocol import graph
from autorouter.hosts import configure
from autorouter.universal import workspace_dir


def proposal(*edits, findings=(), evidence=()):
    return {"summary": "Replacement", "edits": [
        {"path": path, "action": "write", "text": text} for path, text in edits],
        "findings": list(findings), "evidence": list(evidence), "blockers": [],
        "next_action": "Verify the changes.", "help_request": {"objective": "", "files": []}}


def node(name, paths, deps=()):
    return {"id": name, "objective": f"Implement {name}", "files": paths, "depends_on": list(deps)}


class FusionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name)
        self.repo = self.directory / "repo"
        self.repo.mkdir()
        git(self.repo, "init", "-q")
        (self.repo / "a.py").write_text("VALUE = 1\n")
        (self.repo / "b.py").write_text("VALUE = 2\n")
        (self.repo / "test_values.py").write_text(
            "import unittest, a, b\n"
            "class Check(unittest.TestCase):\n"
            "    def test_values(self): self.assertEqual((a.VALUE,b.VALUE),(10,20))\n"
        )
        git(self.repo, "add", ".")
        git(self.repo, "commit", "-qm", "base")
        self.base = ref(self.repo)
        env = patch.dict(os.environ, {"AUTOROUTER_HOME": str(self.directory / "state")})
        env.start()
        self.addCleanup(env.stop)
        cwd = Path.cwd()
        os.chdir(self.repo)
        self.addCleanup(os.chdir, cwd)
        self.fixture = self.directory / "fixture.json"
        self.plan = self.directory / "plan.json"

    def cli(self, *args):
        with redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()) as err:
            try:
                status = fusion_cli.main(list(args))
            except SystemExit as error:
                status = error.code
        return status, json.loads(out.getvalue()) if out.getvalue() else err.getvalue()

    def fixture_run(self, *extra):
        with patch.object(fusion_cli, "Codex", side_effect=AssertionError("mock must remain offline")):
            return self.cli("run", "--quiet", "--provider", "mock", "--mock", str(self.fixture),
                            "--file", "a.py", "--file", "b.py", "--verify", "python3 -m unittest -q",
                            "--graph", str(self.plan), *extra, "Change a and b")

    def sandbox(self):
        if not shutil.which("bwrap"):
            self.skipTest("Bubblewrap is unavailable")
        result = verify(["true"], self.repo, self.directory / "preflight", 5)
        if result.exit_code:
            self.skipTest("Bubblewrap user namespaces are unavailable")

    def test_mock_isolation_publishes_without_touching_user_files(self):
        self.sandbox()
        self.plan.write_text(json.dumps({"tasks": [node("a", ["a.py"]), node("b", ["b.py"])]}))
        self.fixture.write_text(json.dumps({
            "a": proposal(("a.py", "VALUE = 10\n")), "b": proposal(("b.py", "VALUE = 20\n"))}))
        (self.repo / "a.py").write_text("VALUE = 99\n")
        (self.repo / "untracked.txt").write_text("user data\n")
        status, result = self.fixture_run("--mode", "turbo")
        self.assertEqual(status, 0, result)
        self.assertEqual(result["status"], "verified")
        self.assertEqual(result["usage_total"]["reported_tokens"]["input"], None)
        self.assertEqual(result["verification"][0]["exit_code"], 0)
        self.assertEqual(git(self.repo, "show", result["branch"] + ":a.py").stdout, b"VALUE = 10\n")
        self.assertEqual(ref(self.repo), self.base)
        self.assertEqual((self.repo / "a.py").read_text(), "VALUE = 99\n")
        self.assertEqual((self.repo / "untracked.txt").read_text(), "user data\n")
        self.assertTrue((task_path(self.repo, result["id"]) / "integration.patch").is_file())
        status, resumed = self.cli("run", "--resume", result["id"])
        self.assertEqual(status, 0)
        self.assertEqual(resumed, result)

    def test_resume_reuses_accepted_work_and_failed_verification_never_publishes(self):
        self.sandbox()
        self.plan.write_text(json.dumps({"tasks": [node("a", ["a.py"]), node("b", ["b.py"], ["a"])]}))
        self.fixture.write_text(json.dumps({"a": proposal(("a.py", "VALUE = 10\n"))}))
        status, first = self.fixture_run()
        self.assertEqual(status, 2, first)
        self.assertEqual(first["nodes"]["a"]["status"], "done")
        self.assertEqual(first["nodes"]["b"]["status"], "blocked")
        self.fixture.write_text(json.dumps({"b": proposal(("b.py", "VALUE = 19\n"))}))
        status, second = self.cli("run", "--resume", first["id"], "--retry-incomplete",
                                 "--mock", str(self.fixture), "--quiet")
        self.assertEqual(status, 2, second)
        self.assertEqual(second["status"], "failed")
        self.assertEqual([a["node"] for a in second["attempts"]], ["a", "b", "b"])
        self.assertNotEqual(second["verification"][0]["exit_code"], 0)
        self.assertFalse(git(self.repo, "for-each-ref", "refs/heads/autorouter").stdout)
        self.fixture.write_text(json.dumps({"repair": proposal(("b.py", "VALUE = 20\n"))}))
        status, repaired = self.cli("run", "--resume", first["id"], "--retry-incomplete", "--repair",
                                   "--mock", str(self.fixture), "--quiet")
        self.assertEqual(status, 0, repaired)
        self.assertEqual([a["node"] for a in repaired["attempts"]], ["a", "b", "b", "repair"])
        self.assertEqual([r["passed"] for r in repaired["verification"]], [False, True])
        self.assertIn("branch", repaired)

    def test_graph_ownership_and_sensitive_path_checks(self):
        with self.assertRaisesRegex(ValueError, "overlapping"):
            graph({"tasks": [node("a", ["a.py"]), node("b", ["a.py"])]}, ["a.py"], [])
        with self.assertRaisesRegex(ValueError, "cycle"):
            graph({"tasks": [node("a", [], ["b"]), node("b", [], ["a"])]}, [], [])
        with self.assertRaisesRegex(ValueError, "unauthorized"):
            graph({"tasks": [node("a", ["test_values.py"])]}, ["test_values.py"], [])
        for name in ("../a.py", "x/.git/config", ".env", ".netrc", "private.pem", "a\\b"):
            with self.subTest(name=name), self.assertRaises(ValueError):
                path_name(name)
        (self.repo / "link").symlink_to("/tmp")
        git(self.repo, "add", "link")
        git(self.repo, "commit", "-qm", "link")
        with self.assertRaises(ValueError):
            Project(self.repo, ref(self.repo)).read("link/test.txt")

    def test_parallel_really_overlaps_and_consensus_cites_source(self):
        barrier = threading.Barrier(2)
        class Parallel(providers.TextProvider):
            auth = "fixture"
            def __init__(self, name):
                self.name = name
            def models(self):
                return [{"model": "fixture"}]
            def run(self, prompt, schema, model, effort, max_output, **kwargs):
                barrier.wait(timeout=3)
                quote = {"path": "a.py", "quote": "VALUE = 1"}
                return providers.Reply(json.dumps(proposal(findings=["a starts at 1"], evidence=[quote])),
                                       {"input": 11, "output": 5, "cached": 1})
        args = fusion_cli.parser().parse_args(["run", "--strategy", "consensus",
                                               "--provider", "openai", "--context", "a.py"])
        from autorouter.fusion import new_state
        adapters = {name: Parallel(name) for name in ("openai", "local")}
        statuses = {name: adapter.status() for name, adapter in adapters.items()}
        store = fusion_cli.directory_store(self.repo)
        with closing(store.db):
            state = new_state(self.repo, "Review the base", args, adapters, statuses, store)
            directory = task_path(self.repo, state["id"])
            directory.mkdir()
            Run(self.repo, directory, store, state, adapters, statuses, lambda *_: None).execute()
        self.assertEqual(state["status"], "reported")
        self.assertEqual(state["agreement"]["shared_source_quotes"], 1)
        self.assertEqual(totals(state["attempts"])["reported_tokens"], {"input": 22, "output": 10, "cached": 2, "uncached": 20})

    def test_verifier_cannot_access_home_environment_or_gitdir(self):
        self.sandbox()
        secret = self.directory / "secret.txt"
        secret.write_text("test data")
        check = (
            "import os, pathlib, socket; "
            f"assert not pathlib.Path({str(secret)!r}).exists(); "
            "assert not os.getenv('TEST_CREDENTIAL'); "
            "assert '/home' not in os.environ['HOME']; "
            "assert socket.if_nameindex() == [(1, 'lo')]"
        )
        with patch.dict(os.environ, {"TEST_CREDENTIAL": "fixture"}):
            result = verify(["python3", "-c", check], self.repo, self.directory / "verified.log", 5)
        self.assertEqual(result.exit_code, 0, (self.directory / "verified.log").read_text())

    def test_revision_change_blocks_integration(self):
        self.sandbox()
        self.plan.write_text(json.dumps({"tasks": [node("a", ["a.py"]), node("b", ["b.py"])]}))
        self.fixture.write_text(json.dumps({"a": proposal(("a.py", "VALUE = 10\n"))}))
        status, first = self.fixture_run("--plan-only")
        self.assertEqual(status, 0, first)
        git(self.repo, "commit", "--allow-empty", "-qm", "new base")
        status, message = self.cli("run", "--resume", first["id"], "--mock", str(self.fixture))
        self.assertEqual(status, 1)
        self.assertIn("HEAD changed", message)

    def test_manual_claude_handoff_is_imported_without_a_provider_session(self):
        self.sandbox()
        self.plan.write_text(json.dumps({"tasks": [node("patch", ["a.py", "b.py"])]}))
        self.fixture.write_text("{}")
        status, first = self.fixture_run("--plan-only")
        self.assertEqual(status, 0, first)
        status, export = self.cli("handoff", "anthropic", first["id"], "--node", "patch")
        self.assertEqual(status, 0, export)
        self.assertEqual(export["revision"], self.base)
        result = self.directory / "result.json"
        result.write_text(json.dumps(proposal(("a.py", "VALUE = 10\n"), ("b.py", "VALUE = 20\n"))))
        self.assertIn("result_schema", export)
        self.assertIn("a.py", export["owner"])
        out = self.directory / "packet.json"
        status, written = self.cli("handoff", "anthropic", first["id"], "--node", "patch", "--out", str(out))
        self.assertEqual(status, 0, written)
        self.assertEqual(oct(out.stat().st_mode & 0o777), "0o600")
        result.write_text("```json\n" + result.read_text() + "\n```")
        status, final = self.cli("handoff", "anthropic", first["id"], "--node", "patch",
                                 "--result", str(result), "--continue")
        self.assertEqual(status, 0, final)
        self.assertEqual(final["status"], "verified")
        self.assertEqual(final["nodes"]["patch"]["handoff"]["provider"], "anthropic-native")
        self.assertEqual(final["usage_total"]["calls"], 0)

    def test_rate_limit_circuit_checkpoints_without_repeating_the_request(self):
        class Limited(providers.TextProvider):
            name, auth, calls = "local", "fixture", 0
            def models(self):
                return [{"model": "fixture"}]
            def run(self, *args, **kwargs):
                self.calls += 1
                raise providers.ProviderError("Provider returned HTTP 429", limited=True)
        limited = Limited()
        with patch.object(fusion_cli, "availability", return_value=limited):
            status, state = self.cli("run", "--provider", "local", "--quiet", "Review")
            self.assertEqual(status, 2, state)
            self.assertEqual(state["usage_total"]["rate_limited"], 1)
            status, state = self.cli("run", "--resume", state["id"], "--retry-incomplete", "--quiet")
        self.assertEqual(status, 2, state)
        self.assertEqual(limited.calls, 1)
        self.assertIn("cooling down", state["nodes"]["work"]["error"])

    def test_pre_dispatch_budget_and_no_change_verification(self):
        self.sandbox()
        status, result = self.cli("run", "--verify", "true", "--quiet")
        self.assertEqual(status, 0)
        self.assertEqual((result["strategy"], result["usage_total"]["calls"]), ("deterministic", 0))
        self.assertNotIn("branch", result)
        self.fixture.write_text(json.dumps({"work": proposal()}))
        status, result = self.cli("run", "--provider", "mock", "--mock", str(self.fixture),
                                  "--max-tokens", "256", "--quiet", "Review")
        self.assertEqual(status, 2)
        self.assertEqual(result["usage_total"]["calls"], 0)
        self.assertIn("budget", result["nodes"]["work"]["error"])

    def test_empty_unittest_discovery_is_not_verification(self):
        self.sandbox()
        status, result = self.cli("run", "--verify", "python3 -m unittest discover -p no_matches.py",
                                  "--quiet")
        self.assertEqual(status, 2, result)
        self.assertIn(result["verification"][0]["exit_code"], (0, 5))
        self.assertFalse(result["verification"][0]["passed"])

    def test_memory_grants_and_skill_hashes(self):
        from autorouter.fusion import source_context
        from types import SimpleNamespace
        vault = self.directory / "vault"
        vault.mkdir()
        (vault / "plan.md").write_text("# Saturn architecture\nUse the ledger.\n")
        source = self.directory / "small"
        source.mkdir()
        skill = source / "SKILL.md"
        skill.write_text("# Review\nCheck the ledger.\n")
        configure(SimpleNamespace(target="codex", write=False, revoke=False, vault=vault,
                                  graph=None, skill=[skill], catalog=None), self.repo)
        data = source_context(self.repo, ("openai",), "Saturn", ["small"], 4000)
        self.assertEqual({e["kind"] for e in data}, {"operator-approved-skill", "unverified-obsidian-excerpt"})
        self.assertEqual(source_context(self.repo, ("local",), "Saturn", [], 4000), [])
        skill.write_text("# Changed")
        with self.assertRaisesRegex(ValueError, "changed"):
            source_context(self.repo, ("openai",), "Saturn", ["small"], 4000)
        self.assertTrue((workspace_dir(self.repo) / "profile.json").is_file())


class ProviderTests(unittest.TestCase):
    def test_auth_and_allowance_never_infer_spending_permission(self):
        allowance = {"ordinaryUsageAllowed": True, "rateLimitsByLimitId": {"codex": {
            "primary": {"usedPercent": 41, "resetsAt": 100}, "credits": {"hasCredits": False, "unlimited": False}}}}
        self.assertTrue(providers.included_usage(allowance))
        allowance["rateLimitsByLimitId"]["codex"]["credits"]["hasCredits"] = True
        self.assertFalse(providers.included_usage(allowance))
        allowance["ordinaryUsageAllowed"] = None
        self.assertFalse(providers.included_usage(allowance))
        self.assertEqual(providers.official_windows(allowance)["codex"][0]["usedPercent"], 41)
        for endpoint in ("http://192.168.1.1:8080/v1", "http://localhost:8080/v1",
                         "http://127.0.0.1:8080/v1?foo=bar"):
            with self.assertRaises(ValueError):
                providers.local_url(endpoint)
        with patch.dict(os.environ, {"OPENAI_API_KEY": "fixture", "ANTHROPIC_API_KEY": "fixture",
                                     "SSH_AUTH_SOCK": "fixture"}):
            self.assertTrue({"OPENAI_API_KEY", "ANTHROPIC_API_KEY", "SSH_AUTH_SOCK"}.isdisjoint(providers.codex_env()))
            with self.assertRaises(providers.ProviderError):
                providers.Anthropic.headers()

    def test_codex_native_threads_emit_usage_and_use_standard_speed(self):
        transcript = []
        class Server:
            def __init__(self, event, **options):
                self.event = event
            def call(self, method, params=None):
                transcript.append((method, params))
                if method == "config/read":
                    return {"config": {}}
                if method == "account/read":
                    return {"account": {"type": "chatgpt", "planType": "plus"}}
                if method == "account/rateLimits/read":
                    return {"ordinaryUsageAllowed": True, "rateLimits": {
                        "credits": {"hasCredits": False, "unlimited": False}}}
                return {"thread": {"id": "test-thread"}}
            def turn(self, thread, model, effort, prompt, schema, **options):
                transcript.append(("turn/start", options["options"]))
                tokens = sum(method == "turn/start" for method, _ in transcript) * 55
                self.event({"method": "thread/tokenUsage/updated", "params": {"threadId": thread,
                            "tokenUsage": {"total": {"inputTokens": tokens, "outputTokens": tokens,
                                                     "cachedInputTokens": 0}}}})
                return "{}"
            def close(self):
                pass
        with patch.object(providers, "RPC", Server), patch.object(providers, "native_binary", return_value="/official/codex"):
            adapter = providers.Codex()
            try:
                first = adapter.run("first", {}, "test-model", "low", 200)
                second = adapter.run("second", {}, "test-model", "low", 200, thread=first.thread)
            finally:
                adapter.close()
        self.assertEqual(first.usage["input"], 55)
        self.assertEqual(second.usage["input"], 55)
        self.assertEqual(sum(m == "thread/start" for m, _ in transcript), 1)
        self.assertEqual(sum(m == "thread/resume" for m, _ in transcript), 1)
        self.assertIn(("turn/start", {"serviceTierForTurn": "default"}), transcript)


if __name__ == "__main__":
    unittest.main()
