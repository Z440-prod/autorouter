#!/usr/bin/env python3
"""Retry only runs lost to infrastructure: a job GitHub never started. Real failures are never retried.

Usage: retry.py OWNER/REPO RUN_ID"""
import json
import subprocess
import sys

MAX_ATTEMPTS = 3
GATE = "CI / Release Gate"


def should_retry(attempt, jobs):
    """True when every unsuccessful job (the gate aside) never ran a single step."""
    bad = [j for j in jobs if j.get("name") != GATE and j.get("conclusion") not in {"success", "skipped"}]
    return attempt < MAX_ATTEMPTS and bool(bad) and all(
        j.get("conclusion") in {"cancelled", "failure"} and not j.get("steps") and not j.get("runner_name")
        for j in bad)


def main(repo, run):
    def gh(*args):
        return subprocess.run(["gh", *args], check=True, capture_output=True, text=True).stdout
    attempt = json.loads(gh("api", f"repos/{repo}/actions/runs/{run}"))["run_attempt"]
    jobs = json.loads(gh("api", f"repos/{repo}/actions/runs/{run}/jobs?per_page=100"))["jobs"]
    if should_retry(attempt, jobs):
        print(f"attempt {attempt}: jobs never reached a runner; re-running them")
        gh("run", "rerun", run, "--failed", "--repo", repo)
    else:
        print(f"attempt {attempt}: not retried (a job really ran and did not succeed, or the retry limit is reached)")


if __name__ == "__main__":
    main(*sys.argv[1:])
