"""Fusion V5.1: configurable objective limits, spec files, deterministic planning, live streaming, skill/tool audit."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest

from test_fusion_v5 import Base, Lines, ROOT, SRC, isolated_isolation_available

sys.path.insert(0, SRC)
from autorouter import fusion_plan, repo_index  # noqa: E402
from autorouter.fusion_mcp import TOOLS  # noqa: E402
from autorouter.providers import Codex, partial_summary  # noqa: E402


def plan(env, cwd, *args, prompt="Make tests pass"):
    return subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--plan-only", "--quiet", "--provider", "mock",
                           "--mock", str(cwd.parent / "fixture.json"), *args, prompt],
                          capture_output=True, text=True, cwd=cwd, env=env)


class ObjectiveLimits(Base):
    def test_large_objective_passes_and_old_6000_limit_is_gone(self):
        big = "Requirement line.\n" * 2000   # 36000 bytes
        r = plan(self.env, self.repo, "--context-bytes", "120000", "--max-tokens", "100000", prompt=big)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_oversize_is_rejected_loudly_with_guidance_never_truncated(self):
        big = "x" * 70_000
        r = plan(self.env, self.repo, prompt=big)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("--context-bytes", r.stderr + r.stdout)
        self.assertIn("Nothing was truncated", r.stderr + r.stdout)
        r = plan(self.env, self.repo, "--max-objective", "100", prompt="y" * 500)
        self.assertIn("--max-objective", r.stderr + r.stdout)

    def test_spec_file_is_attached_whole_with_receipt_and_secrets_refused(self):
        spec = self.repo.parent / "spec.md"
        spec.write_text("# Spec\n" + "- must handle case %d\n" * 3 % (1, 2, 3))
        r = plan(self.env, self.repo, "--spec", str(spec))
        self.assertEqual(r.returncode, 0, r.stderr)
        state = json.loads(r.stdout)
        self.assertEqual(state["specs"][0]["name"], "spec.md")
        self.assertEqual(state["specs"][0]["bytes"], spec.stat().st_size)
        self.assertIn("must handle case 3", json.dumps(state))
        spec.write_text("token = sk-abcdefghijklmnopqrstuvwxyz123456\n")
        r = plan(self.env, self.repo, "--spec", str(spec))
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("sk-abcdefghijklmnopqrstuvwxyz", r.stdout + r.stderr)
        r = plan(self.env, self.repo, "--spec", str(self.repo.parent / "missing.md"))
        self.assertNotEqual(r.returncode, 0)

    def test_service_hello_exposes_limits(self):
        if not isolated_isolation_available():
            self.skipTest("Bubblewrap unavailable")
        s = Lines("autorouter.fusion_service", self.repo, self.env); self.addCleanup(s.close)
        s.send({"id": 1, "op": "hello"})
        limits = s.until(lambda m: m.get("id") == 1)["data"]["limits"]
        self.assertGreater(limits["objective"], 6000)
        self.assertGreaterEqual(limits["objective_hard"], limits["objective"])


class Planning(unittest.TestCase):
    def index(self):
        files = {"a.py": {"imports": ["b"], "symbols": [], "terms": {}, "bytes": 1}, "b.py": {"imports": [], "symbols": [], "terms": {}, "bytes": 1},
                 "c.py": {"imports": [], "symbols": [], "terms": {}, "bytes": 1}}
        return {"files": files}

    def test_import_components(self):
        self.assertEqual(repo_index.components(self.index(), ["a.py", "b.py", "c.py"]), [["a.py", "b.py"], ["c.py"]])

    def test_parallel_only_when_independent_and_justified(self):
        prof = {"difficulty": "low", "risk": "low"}
        self.assertFalse(fusion_plan.parallel_decision([["a.py", "b.py"]], ["x", "y"], "auto", prof)[0])
        self.assertFalse(fusion_plan.parallel_decision([["a"], ["b"]], ["x"], "auto", prof)[0])
        self.assertFalse(fusion_plan.parallel_decision([["a"], ["b"]], ["x", "y"], "eco", prof)[0])
        self.assertFalse(fusion_plan.parallel_decision([["a"], ["b"]], ["x", "y"], "auto", prof)[0])
        self.assertTrue(fusion_plan.parallel_decision([["a"], ["b"]], ["x", "y"], "turbo", {"difficulty": "high", "risk": "low"})[0])

    def test_effort_is_dynamic_and_bounded(self):
        low, high = {"difficulty": "low", "risk": "low"}, {"difficulty": "high", "risk": "low"}
        self.assertEqual(fusion_plan.effort_for("implementation", "auto", low), "low")
        self.assertEqual(fusion_plan.effort_for("implementation", "auto", high), "medium")
        self.assertEqual(fusion_plan.effort_for("repair", "eco", low), "high")
        self.assertEqual(fusion_plan.effort_for("implementation", "eco", high), "low")

    def test_failure_classification(self):
        self.assertEqual(fusion_plan.classify_failure(limited=True)["action"], "pause")
        self.assertFalse(fusion_plan.classify_failure("insufficient_progress")["retryable"])

    def test_plan_nodes_are_short_and_valid_graph(self):
        nodes = fusion_plan.plan_tasks([["a.py"], ["b.py"]], "Do the thing\n" + "detail " * 5000)["tasks"]
        self.assertTrue(all(len(n["objective"]) <= 900 for n in nodes))


class Streaming(unittest.TestCase):
    def test_partial_summary_is_incremental_and_hides_other_fields(self):
        self.assertEqual(partial_summary('{"edits":[{"path":"a"}],"summary":"Fixed \\"x\\" ok'), 'Fixed "x" ok')
        self.assertEqual(partial_summary('{"edits":[{"pa'), "")
        self.assertEqual(partial_summary('{"summary":"caf\\u00e'), "caf")

    def test_codex_events_forwarded_without_raw_reasoning(self):
        c = Codex(); c.active = "T"; got = []; c.emit = got.append
        for m, p in [("item/agentMessage/delta", {"threadId": "T", "delta": '{"summary":"Hel'}),
                     ("item/agentMessage/delta", {"threadId": "T", "delta": 'lo"}'}),
                     ("item/reasoning/summaryTextDelta", {"threadId": "T", "delta": "Checking"}),
                     ("item/reasoning/textDelta", {"threadId": "T", "delta": "RAW-HIDDEN"}),
                     ("item/commandExecution/outputDelta", {"threadId": "T", "delta": "ok\n"}),
                     ("item/fileChange/patchUpdated", {"threadId": "T", "changes": [{"path": "a.py"}]}),
                     ("item/agentMessage/delta", {"threadId": "OTHER", "delta": "leak"})]:
            c.event({"method": m, "params": p})
        kinds = [e["kind"] for e in got]
        self.assertEqual(kinds, ["assistant-text", "assistant-text", "reasoning-summary", "tool-output", "files"])
        self.assertEqual(got[1]["text"], "Hello")
        self.assertNotIn("RAW-HIDDEN", json.dumps(got)); self.assertNotIn("leak", json.dumps(got))


class SkillAudit(unittest.TestCase):
    ASSETS = ROOT / "src/autorouter/assets/claude-skills"

    def test_skills_reference_only_real_tools_and_forbid_auto_invocation(self):
        skills = sorted(self.ASSETS.glob("*/SKILL.md"))
        self.assertEqual({p.parent.name for p in skills}, {"fusion-task", "fusion-review", "fusion-status", "fusion-submit"})
        self.assertEqual(len(TOOLS), 13)
        for path in skills:
            text = path.read_text()
            m = re.match(r"---\n(.*?)\n---\n", text, re.S)
            self.assertTrue(m, path)
            front = dict(l.split(":", 1) for l in m.group(1).splitlines() if ":" in l)
            self.assertEqual(front["disable-model-invocation"].strip(), "true")
            allowed = front["allowed-tools"].strip()
            for tool in re.findall(r"mcp__fusion__(\w+)", allowed):
                if tool != "fusion_*":
                    self.assertIn(tool, TOOLS, f"{path.parent.name}: {tool}")
            for tool in re.findall(r"`(fusion_\w+)`", text):
                self.assertIn(tool, TOOLS, f"{path.parent.name} body: {tool}")
            self.assertNotRegex(text, r"(?i)ignore previous|api[_ ]key|password")


class LocalBackend(unittest.TestCase):
    def test_backend_selection_prefers_vulkan_only_when_present_and_cpu_is_fallback(self):
        import tempfile
        from autorouter import local_service as L
        with tempfile.TemporaryDirectory() as tmp:
            old = os.environ.get("AUTOROUTER_VULKAN_DIR"); os.environ["AUTOROUTER_VULKAN_DIR"] = tmp
            try:
                self.assertIsNone(L.vulkan_server())
                self.assertEqual(L.choose_server({"backend": "auto", "gpu_layers": None})[1:], ("cpu", 0))
                fake = Path(tmp) / "llama-vulkan-x/llama-x/llama-server"; fake.parent.mkdir(parents=True)
                fake.write_text("#!/bin/sh\necho 'Available devices:'; echo '  Vulkan0: Test GPU'\n"); fake.chmod(0o755)
                self.assertEqual(L.choose_server({"backend": "auto", "gpu_layers": None})[1:], ("vulkan", 99))
                self.assertEqual(L.choose_server({"backend": "auto", "gpu_layers": 20})[2], 20)
                self.assertEqual(L.choose_server({"backend": "cpu", "gpu_layers": None})[1:], ("cpu", 0))
            finally:
                os.environ.pop("AUTOROUTER_VULKAN_DIR") if old is None else os.environ.update(AUTOROUTER_VULKAN_DIR=old)

    def test_assist_policy_and_fallback_without_server(self):
        from autorouter import local_assist
        self.assertEqual(local_assist.POLICY, {"classify": True, "relevance": False, "extract": False, "action": False, "edit": False})
        os.environ["AUTOROUTER_HOME"] = __import__("tempfile").mkdtemp()
        from autorouter import local_service
        local_service.configure(port=1)  # independent of any server the operator is running on the default port
        labels, added = local_assist.refine_labels("anything", [], ["python"])
        self.assertEqual((labels, added), (["python"], None))      # no server running: deterministic result unchanged
        self.assertIsNone(local_assist.pick_relevant("q", {"a": [], "b": []}))


class NativeHandoffPrep(Base):
    def test_prepare_script_assigns_without_claiming_or_calling_a_model(self):
        target = self.repo.parent / "native"
        r = subprocess.run([sys.executable, str(ROOT / "scripts/prepare-native-handoff.py"), str(target)], capture_output=True, text=True, env=self.env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("/fusion-task", r.stdout)
        task = re.search(r"/fusion-task ([0-9a-f]{24})/fix", r.stdout).group(1)
        mcp = Lines("autorouter.fusion_mcp", target, self.env); self.addCleanup(mcp.close)
        mcp.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fusion_tasks", "arguments": {}}})
        text = mcp.read()["result"]["content"][0]["text"]
        self.assertIn(task, text)                                  # visible to the native session
        self.assertNotIn("claim_token", text)                      # not claimed, no token issued


if __name__ == "__main__":
    unittest.main()
