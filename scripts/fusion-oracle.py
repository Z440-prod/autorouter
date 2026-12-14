#!/usr/bin/env python3
"""Black-box record of Fusion's behavior, for comparing a replacement with the Python original.

Each scenario runs the given command line only, with the offline mock provider, and records exit
codes, JSON output, and the Git refs, published content and working tree it leaves behind.

  fusion-oracle.py record                     write tests/oracle/fusion.json from the Python code
  fusion-oracle.py compare --impl CMD ...     check another implementation against that record
"""
import argparse
import difflib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_guard import guarded  # noqa: E402

PROJECT = Path(__file__).resolve().parent.parent
GOLDEN = PROJECT / "tests/oracle/fusion.json"
VERIFY = ["--verify", "python3 -m unittest -q"]
# Wall-clock and host measurements: present in both implementations, never equal.
VOLATILE = re.compile(r"(^|_)(seconds|elapsed|duration|at|time|created|updated|started|finished|pid|ms)$"
                      r"|^(elapsed|duration|timings?|latency)")


def proposal(*edits, **extra):
    return {"summary": "Replacement", "edits": [
        {"path": path, "action": "write", "text": text} for path, text in edits],
        "findings": [], "evidence": [], "blockers": [], "next_action": "Verify the changes.",
        "help_request": {"objective": "", "files": []}, **extra}


def node(name, paths, deps=()):
    return {"id": name, "objective": f"Implement {name}", "files": paths, "depends_on": list(deps)}


def two_tasks(deps=()):
    return {"plan": {"tasks": [node("a", ["a.py"]), node("b", ["b.py"], deps)]}}


GOOD = {"a": proposal(("a.py", "VALUE = 10\n")), "b": proposal(("b.py", "VALUE = 20\n"))}


def run(*extra, objective="Change a and b"):
    return ["run", "--quiet", "--provider", "mock", "--mock", "{fixture}", "--file", "a.py",
            "--file", "b.py", *VERIFY, "--graph", "{plan}", *extra, objective]


def resume(*extra):
    return ["run", "--resume", "{id}", "--mock", "{fixture}", "--quiet", *extra]


# Each step: files to write first, then the command. "{id}" is the latest task identifier.
SCENARIOS = {
    "verified_publication_leaves_user_files_alone": [
        {**two_tasks(), "fixture": GOOD, "dirty": True, "run": run("--mode", "turbo")},
        {"run": ["run", "--resume", "{id}"]},
    ],
    "failed_verification_blocks_publication_then_repair": [
        {**two_tasks(["a"]), "fixture": {"a": GOOD["a"]}, "run": run()},
        {"fixture": {"b": proposal(("b.py", "VALUE = 19\n"))}, "run": resume("--retry-incomplete")},
        {"fixture": {"repair": proposal(("b.py", "VALUE = 20\n"))},
         "run": resume("--retry-incomplete", "--repair")},
    ],
    "edit_outside_ownership_is_rejected": [
        {**two_tasks(), "fixture": {"a": proposal(("test_values.py", "pass\n")), "b": GOOD["b"]},
         "run": run()},
    ],
    "escaping_and_secret_paths_are_rejected": [
        {**two_tasks(), "fixture": {"a": proposal(("../escape.py", "x\n")),
                                    "b": proposal((".env", "K=v\n"))}, "run": run()},
    ],
    "plan_only_then_changed_base_is_refused": [
        {**two_tasks(), "fixture": GOOD, "run": run("--plan-only")},
        {"commit": "new base", "run": resume()},
    ],
    "manual_handoff_is_verified_without_a_provider_call": [
        {"plan": {"tasks": [node("patch", ["a.py", "b.py"])]}, "fixture": {}, "run": run("--plan-only")},
        {"run": ["handoff", "anthropic", "{id}", "--node", "patch"]},
        {"result": proposal(("a.py", "VALUE = 10\n"), ("b.py", "VALUE = 20\n")),
         "run": ["handoff", "anthropic", "{id}", "--node", "patch", "--result", "{result}", "--continue"]},
    ],
    "no_change_verification_spends_nothing": [
        {"run": ["run", "--verify", "true", "--quiet"]},
    ],
    "token_budget_stops_before_dispatch": [
        {"fixture": {"work": proposal()},
         "run": ["run", "--provider", "mock", "--mock", "{fixture}", "--max-tokens", "256", "--quiet",
                 "Review"]},
    ],
    "empty_test_discovery_is_not_verification": [
        {"run": ["run", "--verify", "python3 -m unittest discover -p no_matches.py", "--quiet"]},
    ],
    "unverified_change_is_not_published": [
        {**two_tasks(), "fixture": GOOD,
         "run": ["run", "--quiet", "--provider", "mock", "--mock", "{fixture}", "--file", "a.py",
                 "--file", "b.py", "--graph", "{plan}", "Change a and b"]},
    ],
}


def git(repo, *args):
    env = dict(os.environ, GIT_AUTHOR_DATE="2000-01-01T00:00:00Z", GIT_COMMITTER_DATE="2000-01-01T00:00:00Z")
    return subprocess.run(["git", "-C", str(repo), *args], env=env, check=True,
                          capture_output=True, text=True).stdout


def repository(repo):
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.name", "oracle")
    git(repo, "config", "user.email", "oracle@invalid")
    (repo / "a.py").write_text("VALUE = 1\n")
    (repo / "b.py").write_text("VALUE = 2\n")
    (repo / "test_values.py").write_text(
        "import unittest, a, b\nclass Check(unittest.TestCase):\n"
        "    def test_values(self): self.assertEqual((a.VALUE,b.VALUE),(10,20))\n")
    git(repo, "add", ".")
    git(repo, "commit", "-qm", "base")


def state_of(repo):
    branches = {}
    for line in git(repo, "for-each-ref", "--format=%(refname:short)", "refs/heads").split():
        branches[line] = {name: git(repo, "show", f"{line}:{name}")
                          for name in git(repo, "ls-tree", "-r", "--name-only", line).split()}
    return {"branches": branches, "head": git(repo, "log", "-1", "--format=%s").strip(),
            "workingTree": git(repo, "status", "--porcelain").splitlines()}


def scrub(value, key=""):
    if isinstance(value, dict):
        return {k: "<volatile>" if VOLATILE.search(k) and v is not None else scrub(v, k)
                for k, v in value.items()
                # Context measurements exist only in the native loop.
                if not (k == "context" and isinstance(v, dict) and "tool_result_bytes" in v)}
    if isinstance(value, list):
        return [scrub(v, key) for v in value]
    return value


def normalize(record, root, identifiers):
    text = json.dumps(scrub(record), indent=1, sort_keys=True)
    text = text.replace(str(root), "<root>")
    for index, ident in enumerate(identifiers):
        text = text.replace(ident, f"<task{index}>")
    seen = {}

    def number(match):
        return seen.setdefault(match[0], f"<hash{len(seen)}>")

    # Object names and content digests depend on paths and clocks; keep only their equalities.
    text = re.sub(r"(?<![0-9a-f])(?=[0-9a-f]*[a-f])[0-9a-f]{12,64}(?![0-9a-f])", number, text)
    return json.loads(text)


def scenario(steps, command):
    with guarded(".fusion-oracle-") as work:
        root = Path(work)
        repo, files = root / "repo", root / "inputs"
        files.mkdir()
        repository(repo)
        env = {"PATH": os.environ["PATH"], "HOME": str(root), "AUTOROUTER_HOME": str(root / "state"), "AUTOROUTER_CONTEXT": "0",
               "PYTHONPATH": str(PROJECT / "src"), "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1"}
        records, identifiers = [], []
        for step in steps:
            for name in ("plan", "fixture", "result"):
                if name in step:
                    (files / f"{name}.json").write_text(json.dumps(step[name]))
            if step.get("dirty"):
                (repo / "a.py").write_text("VALUE = 99\n")
                (repo / "untracked.txt").write_text("user data\n")
            if "commit" in step:
                git(repo, "commit", "--allow-empty", "-qm", step["commit"])
            values = {name: str(files / f"{name}.json") for name in ("plan", "fixture", "result")}
            values["id"] = identifiers[-1] if identifiers else ""
            args = [part.format(**values) if part.startswith("{") else part for part in step["run"]]
            done = subprocess.run([*command, *args], cwd=repo, env=env, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, timeout=180)
            try:
                output = json.loads(done.stdout)
            except ValueError:
                output = done.stdout
            if isinstance(output, dict) and re.fullmatch(r"[\w-]{8,64}", str(output.get("id", ""))) \
                    and output["id"] not in identifiers:
                identifiers.append(output["id"])
            records.append({"args": step["run"], "exit": done.returncode, "output": output,
                            "errors": done.stderr.strip().splitlines()[-3:], "repository": state_of(repo)})
        return normalize(records, root, identifiers)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("action", choices=("record", "compare"))
    parser.add_argument("--impl", default=f"{shlex.quote(sys.executable)} -m autorouter.native",
                        help="command line that accepts the autorouter arguments")
    parser.add_argument("--only", nargs="+", choices=SCENARIOS)
    options = parser.parse_args()
    if not shutil.which("bwrap"):
        sys.exit("Bubblewrap is required: verification runs inside it")
    command = shlex.split(options.impl)
    results = {name: scenario(SCENARIOS[name], command)
               for name in options.only or SCENARIOS}
    if options.action == "record":
        GOLDEN.parent.mkdir(exist_ok=True)
        GOLDEN.write_text(json.dumps(results, indent=1, sort_keys=True) + "\n")
        for name, records in results.items():
            print(name, [(r["exit"], r["output"].get("status") if isinstance(r["output"], dict) else None)
                         for r in records])
        return
    golden = json.loads(GOLDEN.read_text())
    failed = [name for name, records in results.items() if records != golden.get(name)]
    for name in failed:
        sys.stdout.writelines(list(difflib.unified_diff(
            *(json.dumps(x, indent=1, sort_keys=True).splitlines(True)
              for x in (golden.get(name), results[name])), "python", "candidate"))[:40])
    print(f"{len(results) - len(failed)}/{len(results)} scenarios match; differ: {failed}")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
