#!/usr/bin/env python3
"""Qwen-assisted versus deterministic classification and file retrieval on matched inputs. Local only, EUR 0.

classification: the 23 suite tasks through the routing path (profile labels, then planned reasoning effort).
retrieval: 20 hand-labelled queries against this repository's committed source (labels were written by the
  author of this script, who knows the code: a small, single-labeller set).
Usage: eval-qwen-v52.py OUT.json PORT      (an already-running llama-server on PORT)"""
import json
import os
from pathlib import Path
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src")); sys.path.insert(0, str(ROOT / "benchmarks/fusion-suite"))
from tasks import T                                                      # noqa: E402
from autorouter import fusion, fusion_plan, local_assist, local_service, repo_index  # noqa: E402
from autorouter.fusion_git import Project, ref                           # noqa: E402
from autorouter.fusion_policy import classify                            # noqa: E402

S = "src/autorouter/"
QUERIES = [
    ("A cancelled request to the local model keeps generating on the server", "providers.py"),
    ("Reported cached token counts from a Codex turn are wrong", "providers.py"),
    ("Two workers were allowed to own the same file path", "fusion_git.py"),
    ("The sandbox running verification can reach the network", "fusion_git.py"),
    ("A malformed worker reply with duplicate JSON keys should be refused", "fusion_protocol.py"),
    ("A task graph with a dependency cycle is accepted", "fusion_protocol.py"),
    ("A second Claude session can claim a subtask that is already taken", "fusion_mcp.py"),
    ("Independent groups of files are not executed in parallel", "fusion_plan.py"),
    ("Eco mode should use lower reasoning effort", "fusion_plan.py"),
    ("Security tasks should receive a second opinion from another provider", "fusion_policy.py"),
    ("Provider usage totals across attempts are added incorrectly", "fusion.py"),
    ("Resuming a paused task repeats already finished subtasks", "fusion.py"),
    ("The llama server is never stopped after being idle", "local_service.py"),
    ("Pick the GPU build of llama.cpp only when a device is listed", "local_service.py"),
    ("Imports between modules are resolved to the wrong tracked file", "repo_index.py"),
    ("Notes search returns stale results after a Markdown file changes", "memory.py"),
    ("Credential-looking strings must never be indexed", "memory.py"),
    ("The terminal interface gets no event when a task finishes", "fusion_service.py"),
    ("A specification file given on the command line is truncated", "fusion_cli.py"),
    ("Switching the model at a tool boundary in native Codex sessions fails", "native.py"),
]


def rerank(project, index, query, ranked):
    pick = local_assist.pick_relevant(query, {p: index["files"][p]["symbols"] for p in ranked[:8]})
    return [pick, *[p for p in ranked if p != pick]] if pick else ranked


def retrieval():
    project = Project(ROOT, ref(ROOT))
    index = repo_index.load(ROOT, project)
    local_assist.POLICY["relevance"] = True  # measured here; the product does not wire it in
    # No code graph exists under the temporary state directory, so the V5.1 retrieval reduces to path words.
    arms = {"V5.1 (path words, no graph)": lambda q: project.candidates(q)[:4],
            "V5.2 relevant_context": lambda q: fusion.relevant_context(project, q),
            "deterministic index rank": lambda q: [p for p, _ in repo_index.rank(index, q, 8)],
            "index rank + Qwen re-rank": lambda q: rerank(project, index, q, [p for p, _ in repo_index.rank(index, q, 8)])}
    out = {}
    for name, fn in arms.items():
        hit1 = hit4 = size = 0
        started = time.monotonic()
        for query, good in QUERIES:
            got = fn(query)[:4]
            hit1 += bool(got) and got[0] == S + good
            hit4 += S + good in got
            size += sum(index["files"].get(p, {}).get("bytes", 0) for p in got)
        out[name] = {"n": len(QUERIES), "hit_at_1": hit1, "hit_at_4": hit4, "mean_top4_file_bytes": size // len(QUERIES),
                     "mean_latency_s": round((time.monotonic() - started) / len(QUERIES), 3)}
    return {"revision": project.revision, "arms": out}


def classification():
    rows = []
    for task in T:
        base = classify(task["prompt"], task["owned"])
        started = time.monotonic()
        labels, added = local_assist.refine_labels(task["prompt"], task["owned"], base["labels"])
        latency = time.monotonic() - started
        high = bool(added) and bool(set(labels) & {"security", "architecture", "infrastructure"})
        assisted = {**base, "labels": labels, **({"difficulty": "high", "risk": "high"} if high else {})}
        rows.append({"task": task["name"], "added": None if added in base["labels"] else added,
                     "effort": {m: [fusion_plan.effort_for("implementation", m, base),
                                    fusion_plan.effort_for("implementation", m, assisted)] for m in ("eco", "auto")},
                     "latency_s": round(latency, 3)})
    return {"n": len(rows), "labels_added": sum(bool(r["added"]) for r in rows),
            **{f"effort_raised_{m}": sum(r["effort"][m][0] != r["effort"][m][1] for r in rows) for m in ("eco", "auto")},
            "mean_latency_s": round(sum(r["latency_s"] for r in rows) / len(rows), 3), "tasks": rows}


if __name__ == "__main__":
    out, port = sys.argv[1], int(sys.argv[2])
    os.environ["AUTOROUTER_HOME"] = tempfile.mkdtemp()
    local_service.configure(port=port)
    if not local_service.healthy(port):
        sys.exit("No server on that port")
    result = {"classification": classification(), "retrieval": retrieval()}
    Path(out).write_text(json.dumps(result, indent=1) + "\n")
    print(json.dumps({"classification": {k: v for k, v in result["classification"].items() if k != "tasks"},
                      "retrieval": result["retrieval"]}, indent=1))
