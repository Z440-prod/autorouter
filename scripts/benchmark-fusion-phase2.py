#!/usr/bin/env python3
"""Paired offline orchestration benchmark and optional two-turn Codex context ablation."""
import argparse
import json
from pathlib import Path
import random
import runpy
import shlex
import statistics
import subprocess
import sys
import tempfile
import os

support = runpy.run_path(str(Path(__file__).with_name("benchmark-fusion.py")))
history = support["history"]
git_root = Path(__file__).resolve().parents[1]
auto = [sys.executable, "-m", "autorouter.native"]


def interval(values):
    if len(values) < 2:
        return None
    r = random.Random(4901)
    draws = sorted(statistics.mean(r.choices(values, k=len(values))) for _ in range(4000))
    return [draws[100], draws[-101]]


def git(repo, *args):
    subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-C", str(repo), *args], check=True,
                   stdout=subprocess.DEVNULL)


def setup(root, index):
    root.mkdir()
    git(root, "init", "-q")
    value = 17 + 3 * index
    for name in ("alpha", "beta"):
        (root / (name + ".py")).write_text(f"def {name}():\n    return 0\n")
    (root / "ledger.py").write_text("".join(f"# unrelated receipt {i} for month {i % 12}\n"
                                           for i in range(350 + 25 * index)) + f"LEDGER_RATE = {value}\n")
    (root / "test_values.py").write_text(
        "import unittest, alpha, beta\n"
        "class IndependentOracle(unittest.TestCase):\n"
        f"    def test_outcome(self): self.assertEqual((alpha.alpha(), beta.beta()), ({value}, 20))\n"
    )
    git(root, "add", ".")
    git(root, "-c", "user.name=Benchmark", "-c", "user.email=benchmark@localhost", "commit", "-qm", "fixture")
    return value


def fixture(value, root):
    template = {"summary": "Candidate", "findings": [], "evidence": [], "blockers": [],
                "next_action": "Verify", "help_request": {"objective": "", "files": []}}
    edits = {name: {"path": name + ".py", "action": "write", "text": f"def {name}():\n    return {answer}\n"}
             for name, answer in (("alpha", value), ("beta", 20))}
    responses = {"work": {**template, "edits": list(edits.values())},
                 **{name: {**template, "edits": [edit]} for name, edit in edits.items()},
                 "candidate-review": {"findings": []}}
    path = root / "scripted.json"
    path.write_text(json.dumps(responses))
    graph = root / "graph.json"
    graph.write_text(json.dumps({"tasks": [{"id": name, "objective": f"Implement {name}", "files": [edit["path"]],
                                          "depends_on": []} for name, edit in edits.items()]}))
    return path, graph


def pair(directory, num, baseline, *, live=False):
    scratch = directory / str(num)
    scratch.mkdir()
    repo = scratch / "repo"
    value = setup(repo, num)
    scripted, graph = fixture(value, scratch)
    env = {**os.environ, "PYTHONPATH": str(git_root / "src"), "AUTOROUTER_HOME": str(scratch / "state")}
    cmd = [*auto, "run", "--quiet", "--file", "alpha.py", "--file", "beta.py",
           "--verify", "python3 -m unittest -q", "--share-relevant"]
    target = "Use the exact numeric LEDGER_RATE in ledger.py as the literal return value of alpha(). Make beta() return 20."
    if live:
        arms = [("full", ["--provider", "openai", "--review", "off", "--full-context"], env),
                ("compact", ["--provider", "openai", "--review", "off"], env)]
    else:
        mock = ["--provider", "mock", "--mock", str(scripted)]
        arms = [("phase1", mock, {**env, "PYTHONPATH": str(baseline)}),
                ("phase2", mock, env),
                ("review", [*mock, "--review", "same"], env),
                ("parallel", [*mock, "--mode", "turbo", "--graph", str(graph)], env)]
        if num % 2:
            arms[0], arms[1] = arms[1], arms[0]
    rows = []
    for label, args, environment in arms:
        _, row = history(label, [*cmd, *args, target], repo, environment, not live)
        rows.append({"task": ("live" if live else num), **row})
    return rows


def analyze(rows, before, after):
    pairs = {}
    for row in rows:
        pairs.setdefault(row["task"], {})[row["arm"]] = row
    matched = [(arms[before], arms[after]) for arms in pairs.values() if before in arms and after in arms]
    delta = [100 * (y["wall_seconds"] / x["wall_seconds"] - 1) for x, y in matched]
    return {"matched_tasks": len(delta), "verified_before": sum(x["verified"] for x, _ in matched),
            "verified_after": sum(y["verified"] for _, y in matched),
            "mean_paired_latency_change_pct": statistics.mean(delta) if delta else None,
            "bootstrap_95_pct_interval": interval(delta)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-src", type=Path)
    parser.add_argument("--tasks", type=int, choices=range(1, 21), default=8)
    parser.add_argument("--live-context", action="store_true", help="Run two small included-use Codex turns")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="fusion-phase2-") as folder:
        root = Path(folder)
        baseline = options.baseline_src
        if baseline is None:
            snapshot = root / "previous"
            snapshot.mkdir()
            command = ["git", "-C", str(git_root), "archive", "6903cc1", "src"]
            with subprocess.Popen(command, stdout=subprocess.PIPE) as archive:
                subprocess.run(["tar", "-xf", "-", "-C", str(snapshot)], stdin=archive.stdout, check=True)
                if archive.wait():
                    raise RuntimeError(f"Unable to extract baseline. Run {shlex.join(command)}")
            baseline = snapshot / "src"
        rows = [row for num in range(options.tasks) for row in pair(root, num, baseline)]
        result = {"offline": rows, "paired_orchestration": analyze(rows, "phase1", "phase2")}
        if options.live_context:
            result["live_context"] = pair(root, options.tasks, baseline, live=True)
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
