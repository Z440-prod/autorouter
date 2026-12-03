#!/usr/bin/env python3
"""Fail closed: a commit may be released only if it is on main and main's own CI gate succeeded for it.

Usage: release_check.py OWNER/REPO FULL_SHA   (uses the gh CLI; exits non-zero with reasons otherwise)."""
import json
import re
import subprocess
import sys

GATE = "CI / Release Gate"
WORKFLOW = ".github/workflows/ci.yml"


def problems(sha, compare_status, runs, jobs_of):
    """runs: workflow runs for the commit; jobs_of(run id) -> jobs of its latest attempt."""
    found = []
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        return ["give the full 40-character commit SHA"]
    if compare_status not in {"identical", "behind"}:  # main compared with sha: sha must be contained in main
        found.append(f"the commit is not on main (compare status: {compare_status})")
    candidates = [r for r in runs if r.get("head_sha") == sha and r.get("head_branch") == "main"
                  and r.get("event") == "push" and r.get("path") == WORKFLOW]
    if not candidates:
        return found + ["no CI run of this exact commit on main"]
    latest = max(candidates, key=lambda r: (r.get("run_number", 0), r.get("run_attempt", 0)))
    if latest.get("status") != "completed" or latest.get("conclusion") != "success":
        found.append(f"main CI is {latest.get('conclusion') or latest.get('status')}")
    gates = [j for j in jobs_of(latest["id"]) if j.get("name") == GATE]
    if len(gates) != 1 or gates[0].get("conclusion") != "success":
        found.append(f"'{GATE}' did not succeed on main")
    return found


def api(path):
    return json.loads(subprocess.run(["gh", "api", path], check=True, capture_output=True, text=True).stdout)


def main(repo, sha):
    found = problems(sha, api(f"repos/{repo}/compare/main...{sha}").get("status") if re.fullmatch(r"[0-9a-f]{40}", sha)
                     else None, api(f"repos/{repo}/actions/runs?head_sha={sha}&per_page=100")["workflow_runs"],
                     lambda run: api(f"repos/{repo}/actions/runs/{run}/jobs?per_page=100")["jobs"])
    for line in found:
        print("REFUSED", line)
    if not found:
        print(f"release check passed for {sha}")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
