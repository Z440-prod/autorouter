#!/usr/bin/env python3
"""Totals for a matched pilot: only tasks that every listed arm completed. usage: summarize-pilot.py results.jsonl"""
import json
import sys

rows = {(r["task"], r["arm"]): r for r in map(json.loads, open(sys.argv[1]))}
arms = "ABCD"
tasks = sorted({t for t, _ in rows if all((t, a) in rows for a in arms)})


def total(r):
    return r["tokens"]["input"] + r["tokens"]["output"]


out = {"tasks": tasks, "n": len(tasks), "arms": {}}
for a in arms:
    rs = [rows[t, a] for t in tasks]
    out["arms"][a] = {"oracle_passed": sum(r["independently_verified"] for r in rs),
                      "fusion_published": None if a == "A" else sum(r.get("fusion_status") == "verified" for r in rs),
                      "input": sum(r["tokens"]["input"] for r in rs), "output": sum(r["tokens"]["output"] for r in rs),
                      "cached_part_of_input": sum(r["tokens"]["cached"] for r in rs),
                      "uncached_plus_output": sum(total(r) - r["tokens"]["cached"] for r in rs),
                      "wall_seconds": round(sum(r["wall_seconds"] for r in rs), 1)}
# Simulated, not executed: try Qwen first (arm L), and spend arm C's tokens only where Qwen's candidate failed.
if all((t, "L") in rows for t in tasks):
    local = [t for t in tasks if rows[t, "L"]["independently_verified"]]
    out["simulated_qwen_first_then_C"] = {
        "solved_locally": local, "frontier_tokens": sum(total(rows[t, "C"]) for t in tasks if t not in local),
        "arm_C_frontier_tokens": sum(total(rows[t, "C"]) for t in tasks),
        "oracle_passed": sum(rows[t, "L"]["independently_verified"] or rows[t, "C"]["independently_verified"] for t in tasks),
        "local_wall_seconds_added": round(sum(rows[t, "L"]["wall_seconds"] for t in tasks), 1),
        "caveat": "assumes the acceptance command is as strong as the oracle; the product does not escalate automatically"}
print(json.dumps(out, indent=1))
