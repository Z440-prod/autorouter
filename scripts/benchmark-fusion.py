#!/usr/bin/env python3
"""Matched fixture benchmark. --live runs at most four included-use Codex turns."""

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

SOURCE = Path(__file__).resolve().parents[1] / "src"
ORACLE = """import unittest
from alpha import alpha
from beta import beta
class Check(unittest.TestCase):
    def test_alpha(self): self.assertEqual(alpha(), 10)
    def test_beta(self): self.assertEqual(beta(), 20)
"""
OBJECTIVE = "Change alpha() to return exactly integer 10 and beta() to return exactly integer 20."
AUTO = [sys.executable, "-m", "autorouter.native"]


def tree_rss(pid):
    try:
        proc = Path("/proc") / str(pid)
        status = (proc / "status").read_text().splitlines()
        rss = next((int(line.split()[1]) for line in status if line.startswith("VmRSS:")), 0)
        children = (proc / "task" / str(pid) / "children").read_text().split()
        return rss + sum(tree_rss(child) for child in children)
    except (OSError, ValueError):
        return 0


def measure(argv, root, env):
    start = time.monotonic()
    with tempfile.TemporaryFile() as output:
        p = subprocess.Popen(argv, cwd=root, env=env, stdout=output, stdin=subprocess.DEVNULL)
        peak = 0
        while p.poll() is None:
            peak = max(peak, tree_rss(p.pid))
            time.sleep(0.025)
        output.seek(0)
        data = output.read()
    return data, p.returncode, round(time.monotonic() - start, 3), peak or None


def history(label, argv, root, env, fixture):
    raw, exit_code, elapsed, rss = measure(argv, root, env)
    try:
        state = json.loads(raw)
    except ValueError:
        state = {}
    proposals = [p for n in state.get("nodes", {}).values() for p in n.get("handoff", {}).get("changed", [])]
    attempts = state.get("attempts", [])
    return state, {
        "arm": label, "verified": exit_code == 0 and state.get("status") == "verified",
        "fixture_supplies_edits": fixture, "status": state.get("status", "runner_error"),
        "exit_code": exit_code, "failure": state.get("failure") or state.get("error"),
        "strategy": state.get("strategy"), "wall_seconds": elapsed,
        "peak_summed_rss_kib": rss, "coordination_bytes": state.get("coordination_bytes"),
        "models": [a["model"] for a in attempts],
        "duplicate_changed_paths": len(proposals) - len(set(proposals)),
        "input_wire_bytes": sum(a.get("prompt_bytes", 0) for a in attempts),
        "prompt_components": {part: sum(a.get("prompt_parts_bytes", {}).get(part, 0) for a in attempts)
                              for part in sorted({p for a in attempts for p in a.get("prompt_parts_bytes", {})})},
        "budget_overrun": state.get("budget_overrun"),
        **state.get("usage_total", {}),
    }


def setup(root):
    def git(*args):
        subprocess.run(["git", "-C", str(root), *args], check=True, stdout=subprocess.DEVNULL)
    git("init", "-q")
    for mod, value in (("alpha", 1), ("beta", 2)):
        (root / (mod + ".py")).write_text(f"def {mod}():\n    return {value}\n", encoding="utf-8")
    (root / "test_values.py").write_text(ORACLE, encoding="utf-8")
    git("-c", "core.hooksPath=" + os.devnull, "add", ".")
    git("-c", "core.hooksPath=" + os.devnull, "-c", "user.name=AutoRouter",
        "-c", "user.email=benchmark@localhost", "commit", "-qm", "matched base")


def baseline():
    from autorouter.fusion_git import Project, Staging, ref, verify
    from autorouter.fusion_protocol import HANDOFF, handoff
    from autorouter.providers import Codex

    root = Path.cwd()
    base = ref(root)
    project = Project(root, base)
    contents = {name: project.read(name) for name in ("alpha.py", "beta.py")}
    prompt = (OBJECTIVE + " Return the complete text of each changed file with action 'write'. "
              "Set the help objective and file list empty. Source follows.\n"
              + json.dumps(list(contents.values())))
    p = Codex(transport="exec", timeout=60)
    start = time.monotonic()
    try:
        model = next(m for m in p.status()["models"] if m.get("isDefault"))
        reply = p.run(prompt, HANDOFF, model["model"], model.get("defaultReasoningEffort"), 2000)
    finally:
        p.close()
    with tempfile.TemporaryDirectory(prefix="fusion-baseline-") as directory:
        path = Path(directory)
        data = handoff(reply.text, {"files": list(contents)}, contents)
        stage = Staging(project, path)
        commit, changed = stage.commit("candidate", base, data["edits"], "Direct Codex proposal")
        check = verify(["python3", "-m", "unittest", "-q"], stage.worktree("oracle", commit), path / "test.log", 10)
        passed = check.exit_code == 0 and not data["blockers"] and len(changed) == len(contents)
    print(json.dumps({"arm": "direct-codex-exec", "verified": passed, "fixture_supplies_edits": False,
                      "models": [model["model"]], "calls": 1, "failed": int(not passed),
                      "provider_plus_verification_seconds": round(time.monotonic() - start, 3),
                      "reported_tokens": reply.usage, "paid_cost": None, "coordination_bytes": 0}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--local-url", help="Add one Codex plus real local worker run. Requires --live.")
    parser.add_argument("--direct-codex", action="store_true", help=argparse.SUPPRESS)
    options = parser.parse_args()
    if options.local_url and not options.live:
        parser.error("--local-url requires --live")
    if options.direct_codex:
        if not options.live:
            parser.error("--direct-codex requires --live")
        baseline()
        return
    with tempfile.TemporaryDirectory(prefix="fusion-benchmark-") as name:
        d = Path(name)
        repo = d / "repo"
        repo.mkdir()
        setup(repo)
        env = {**os.environ, "PYTHONPATH": str(SOURCE), "AUTOROUTER_HOME": str(d / "state")}
        plan = {"tasks": [{"id": mod, "objective": f"Make {mod}() return exactly integer {value}.",
                           "files": [mod + ".py"], "depends_on": []}
                          for mod, value in (("alpha", 10), ("beta", 20))]}
        graph = d / "graph.json"
        graph.write_text(json.dumps(plan))
        fixture = d / "mock.json"
        def proposal(*mods):
            return {"summary": "Replacement", "edits": [
                {"path": name + ".py", "action": "write", "text": f"def {name}():\n    return {value}\n"}
                for name, value in mods], "findings": [], "evidence": [], "blockers": [],
                "next_action": "Verify independently.", "help_request": {"objective": "", "files": []}}
        dependent = {"tasks": [plan["tasks"][0], {**plan["tasks"][1], "depends_on": ["alpha"]}]}
        fixture.write_text(json.dumps({"alpha": proposal(("alpha", 10)), "beta": proposal(("beta", 20)),
                                       "work": proposal(("alpha", 10), ("beta", 20)), "plan": dependent}))
        base = [*AUTO, "run", "--quiet", "--file", "alpha.py", "--file", "beta.py",
                "--verify", "python3 -m unittest -q", "--mock", str(fixture), "--max-calls", "3"]
        arms = [
            ("offline-single", ["--provider", "mock"], True),
            ("offline-delegated", ["--provider", "mock", "--strategy", "delegated"], True),
            ("offline-dag", ["--provider", "mock", "--graph", str(graph), "--mode", "turbo"], True),
        ]
        if options.live:
            arms.extend([
                ("codex-single", ["--provider", "openai"], False),
                ("codex-eco", ["--provider", "openai", "--mode", "eco"], False),
                ("codex-plus-mock", ["--provider", "openai", "--mode", "turbo",
                                     "--graph", str(graph), "--collaborate-with", "mock"], True),
            ])
        if options.local_url:
            subprocess.run([*AUTO, "connect", "local", "--url", options.local_url], cwd=repo, env=env,
                           check=True, stdout=subprocess.DEVNULL)
            local_graph = d / "local-graph.json"
            beta = {**plan["tasks"][1], "objective": "Replace the number 2 with 20 in beta.py. Return a complete "
                    "write edit with full beta.py replacement. All findings, evidence, blockers and help files "
                    "should be empty lists. The help objective should be an empty string."}
            local_graph.write_text(json.dumps({"tasks": [plan["tasks"][0], beta]}))
            arms.append(("codex-plus-local", ["--provider", "openai", "--mode", "turbo",
                         "--graph", str(local_graph), "--collaborate-with", "local", "--max-output", "420"], False))
        results = []
        for label, args, mocked in arms:
            state, row = history(label, [*base, *args, OBJECTIVE], repo, env, mocked)
            results.append(row)
        if options.live:
            raw, code, elapsed, peak = measure([sys.executable, str(Path(__file__).resolve()),
                                                "--live", "--direct-codex"], repo, env)
            if code:
                row = {"arm": "direct-codex-exec", "verified": False, "exit_code": code}
            else:
                row = json.loads(raw)
            results.append({**row, "wall_seconds": elapsed, "peak_summed_rss_kib": peak})
        warm = [measure([*AUTO, "status", "--task", state["id"]], repo, env)[2] for _ in range(5)] if state.get("id") else []
        cold = [measure([*AUTO, "run", "--help"], repo, env)[2] for _ in range(5)]
        print(json.dumps({"runs": results, "cold_new_process_help_median_seconds": statistics.median(cold),
                          "existing_checkpoint_read_median_seconds": statistics.median(warm) if warm else None,
                          "rss_sampling_interval_seconds": 0.025}, indent=2))


if __name__ == "__main__":
    main()
