#!/usr/bin/env python3
"""The single required check. Passes only when every mandatory job exists and succeeded.

Environment: NEEDS (toJSON(needs)), JOBS_FILE (the run's jobs as returned by the Actions API)."""
import json
import os
import sys

NEEDED = ("portable", "linux", "secrets")
JOBS = tuple(f"portable ({os_name}, {python})" for os_name in ("ubuntu-24.04", "macos-15", "windows-2025")
             for python in ("3.11", "3.13")) + ("linux", "secrets")


def problems(needs, jobs):
    found = [f"job group {name}: {needs.get(name, {}).get('result', 'missing')}" for name in NEEDED
             if needs.get(name, {}).get("result") != "success"]
    by_name = {job["name"]: job.get("conclusion") for job in jobs}
    found += [f"{name}: {by_name.get(name, 'missing') or 'unfinished'}" for name in JOBS
              if by_name.get(name) != "success"]
    return found


def main():
    jobs = json.load(open(os.environ["JOBS_FILE"], encoding="utf-8"))
    found = problems(json.loads(os.environ["NEEDS"]), jobs)
    for line in found:
        print("FAIL", line)
    print("gate: " + ("CLOSED" if found else f"open, {len(JOBS)} mandatory jobs succeeded"))
    sys.exit(1 if found else 0)


if __name__ == "__main__":
    main()
