#!/usr/bin/env python3
"""Compare equivalent local launcher commands without issuing model prompts."""
import argparse
import json
import statistics
import subprocess
import time
from pathlib import Path


def measure(launcher, args, count):
    results = []
    for _ in range(count):
        start = time.perf_counter_ns()
        subprocess.run([launcher, *args], check=True, timeout=30,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        results.append((time.perf_counter_ns() - start) / 1_000_000)
    results.sort()
    return {"median_ms": round(statistics.median(results), 3),
            "p95_ms": round(results[(95 * count + 99) // 100 - 1], 3),
            "samples": count}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    commands = [(("version",), 31), (("run", "--help"), 31), (("models",), 9)]
    result = {}
    for launcher in (args.baseline.resolve(), args.candidate.resolve()):
        version = subprocess.check_output([launcher, "version"], text=True, timeout=30).strip()
        result[version] = {" ".join(command): measure(launcher, command, count)
                           for command, count in commands}
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
