#!/usr/bin/env python3
"""Live comparison of routing arms on small tasks with hidden verifiers. Uses subscription allowance.

direct-astra  one turn pinned to gpt-6.3-astra at high effort
auto-task     AUTO chooses once, at launch
auto-midturn  AUTO through the terminal relay, which may switch inside the turn

Every catalog model is Code Mode only, so all arms run with Code Mode.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import random
import resource
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
ARMS = ("direct-astra", "auto-task", "auto-midturn")

# name: (prompt, visible files, hidden verifier)
TASKS = {
    "localized-repair": (
        "`python3 -m unittest` fails. Find the bug and fix it without editing the tests.",
        {"pager.py": "def page(items, number, size):\n    start = number * size\n"
                     "    return items[start:start + size]\n",
         "test_pager.py": "import unittest\nfrom pager import page\n\nclass T(unittest.TestCase):\n"
                          "    def test_first(self):\n        self.assertEqual(page([1,2,3,4], 1, 2), [1,2])\n"},
        "from pager import page\nassert page(list(range(10)),2,3)==[3,4,5]\nassert page([1],2,5)==[]\n"),
    "multi-file-change": (
        "Rename the configuration key `timeout` to `timeout_seconds` everywhere. Old config files "
        "that still use `timeout` must keep working, and the new key wins if both are present.",
        {"config.py": "DEFAULTS = {'timeout': 30, 'retries': 2}\n\ndef load(raw):\n"
                      "    merged = dict(DEFAULTS)\n    merged.update(raw)\n    return merged\n",
         "client.py": "from config import load\n\ndef deadline(raw, now):\n"
                      "    return now + load(raw)['timeout']\n"},
        "from config import load\nfrom client import deadline\n"
        "assert deadline({},0)==30\nassert deadline({'timeout':5},0)==5\n"
        "assert deadline({'timeout_seconds':7},0)==7\n"
        "assert deadline({'timeout':5,'timeout_seconds':7},0)==7\n"
        "assert load({})['timeout_seconds']==30\n"),
    "concurrency-debug": (
        "Counter.add is used from many threads and totals are sometimes too low. Diagnose the race "
        "and fix it. `add_many` must stay atomic with respect to `drain`.",
        {"counter.py": "import threading\n\nclass Counter:\n    def __init__(self):\n"
                       "        self.total = 0\n        self.lock = threading.Lock()\n\n"
                       "    def add(self, n):\n        value = self.total\n        self.total = value + n\n\n"
                       "    def add_many(self, values):\n        for n in values:\n            self.add(n)\n\n"
                       "    def drain(self):\n        value, self.total = self.total, 0\n        return value\n"},
        "import sys,threading\nsys.setswitchinterval(1e-6)\nfrom counter import Counter\n"
        "c=Counter()\nts=[threading.Thread(target=lambda:[c.add(1) for _ in range(5000)]) for _ in range(8)]\n"
        "[t.start() for t in ts];[t.join(20) for t in ts]\nassert not any(t.is_alive() for t in ts)\n"
        "assert c.drain()==40000\nseen=[];stop=threading.Event()\n"
        "def drainer():\n    while not stop.is_set(): seen.append(c.drain())\n"
        "d=threading.Thread(target=drainer);d.start()\nfor _ in range(2000): c.add_many([1,1,1])\n"
        "stop.set();d.join(20)\nseen.append(c.drain())\nassert sum(seen)==6000\n"
        "assert all(v%3==0 for v in seen)\n"),
    "design-feature": (
        "Implement `resolve(graph)` in order.py: given {task: [dependencies]}, return a deterministic "
        "execution order (alphabetical among ready tasks). Dependencies that are not keys are tasks "
        "with no dependencies. Raise ValueError naming the tasks in a cycle, and only those tasks.",
        {"order.py": "def resolve(graph):\n    raise NotImplementedError\n"},
        "from order import resolve\nassert resolve({'b':['a'],'c':['a'],'a':[]})==['a','b','c']\n"
        "assert resolve({'z':['q'],'a':[]})==['a','q','z']\nassert resolve({})==[]\n"
        "assert resolve({'a':['z']*3})==['z','a']\n"
        "try: resolve({'a':['b'],'b':['a'],'c':['a'],'d':[]})\n"
        "except ValueError as e: m=str(e); assert \"a\" in m and \"b\" in m and \"'c'\" not in m and \"'d'\" not in m\n"
        "else: raise AssertionError('cycle accepted')\n"),
}


def rollout(thread):
    """Per-request usage and the models used, from the engine's own session record."""
    home = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex"))
    files = list((home / "sessions").rglob(f"*{thread}.jsonl"))
    assert len(files) == 1, f"session record for {thread} not found"
    total, requests, models = {}, 0, []
    for line in files[0].read_text().splitlines():
        entry = json.loads(line)
        payload = entry.get("payload") or {}
        if entry.get("type") == "turn_context":
            models.append(f"{payload.get('model')}:{payload.get('effort')}")
        info = payload.get("info") if payload.get("type") == "token_count" else None
        if info and info["total_token_usage"] != total:
            total, requests = info["total_token_usage"], requests + 1
    cached = total.get("cached_input_tokens", 0)
    return {"provider_requests": requests, "uncached_input": total.get("input_tokens", 0) - cached,
            "cached_input": cached, "output": total.get("output_tokens", 0),
            "turn_models": models}


def used_percent(runtime, env):
    out = subprocess.run([runtime, "usage"], env=env, capture_output=True, text=True,
                         stdin=subprocess.DEVNULL, timeout=60, check=True)
    return json.loads(out.stdout)["windows"]["codex"][0]["usedPercent"]


def run_arm(arm, task, runtime, engine, work):
    prompt, files, verifier = TASKS[task]
    root = Path(tempfile.mkdtemp(dir=work))
    repo = root / "repo"
    repo.mkdir()
    for name, text in files.items():
        (repo / name).write_text(text)
    subprocess.run(["git", "init", "-q", repo], check=True)
    # Private state: no saved pins and no routing history carried between runs.
    env = dict(os.environ, XDG_STATE_HOME=str(root / "state"), XDG_RUNTIME_DIR=str(root))
    if arm == "direct-astra":
        state = root / "state" / "autorouter" / "velocity"
        state.mkdir(parents=True, mode=0o700)
        (state / "preferences.json").write_text('{"model":"gpt-6.3-astra","effort":"high"}')
        (state / "preferences.json").chmod(0o600)
    before = used_percent(runtime, env)
    switches = []
    cpu = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.monotonic()
    if arm == "auto-midturn":
        (root / "engine").mkdir()
        shutil.copy2(HERE / "test-velocity-routing.py", root / "engine" / "codex")
        (root / "engine" / "codex-code-mode-host").symlink_to(engine.with_name("codex-code-mode-host"))
        env.update(AUTOROUTER_VELOCITY_CODEX=str(root / "engine" / "codex"), FIXTURE_ENGINE=str(engine),
                   FIXTURE_EVENTS=str(root / "events"), PYTHONPATH=os.pathsep.join(sys.path),
                   FIXTURE_PROMPTS=json.dumps([prompt]))
        if not os.environ.get("FIXTURE_DRY"):
            env["FIXTURE_LIVE"] = "1"
        command = [runtime, "native"]
    else:
        command = [runtime, "exec", "--json", "--", prompt]
    done = subprocess.run(command, cwd=repo, env=env, stdin=subprocess.DEVNULL,
                          capture_output=True, text=True, timeout=600)
    wall = time.monotonic() - start
    spent = resource.getrusage(resource.RUSAGE_CHILDREN)
    result = {"arm": arm, "task": task, "wall_seconds": round(wall, 1), "exit": done.returncode,
              "cpu_seconds": round(spent.ru_utime + spent.ru_stime - cpu.ru_utime - cpu.ru_stime, 1),
              "used_percent_delta": used_percent(runtime, env) - before}
    if done.returncode:
        result.update(passed=False, error=done.stderr[-600:])
        return result
    if arm == "auto-midturn":
        events = json.loads((root / "events").read_text())
        switches = [e["params"]["message"] for e in events if e.get("method") == "warning"
                    and e["params"]["message"].startswith("AUTO switched")]
        thread = next(e["params"]["threadId"] for e in events
                      if e.get("method") == "thread/tokenUsage/updated")
        commands = [e["params"]["item"] for e in events if e.get("method") == "item/completed"
                    and e["params"]["item"]["type"] == "commandExecution"]
        result["failed_commands"] = sum(bool(c.get("exitCode")) for c in commands)
    else:
        events = [json.loads(line) for line in done.stdout.splitlines() if line.startswith("{")]
        thread = next(e["thread_id"] for e in events if e.get("type") == "thread.started")
        result["failed_commands"] = sum(
            bool(e["item"].get("exit_code")) for e in events
            if e.get("type") == "item.completed" and e["item"]["type"] == "command_execution")
    result.update(rollout(thread), switches=len(switches), thread=thread)
    check = root / "verify.py"
    check.write_text(f"import sys\nsys.path.insert(0, {str(repo)!r})\n{verifier}")
    verified = subprocess.run([sys.executable, "-B", str(check)], cwd=root, capture_output=True,
                              text=True, timeout=60)
    result["passed"] = verified.returncode == 0
    return result


def self_check():
    """Every verifier must reject the untouched task, or a pass would mean nothing."""
    for name, (_, files, verifier) in TASKS.items():
        with tempfile.TemporaryDirectory() as work:
            for path, text in files.items():
                (Path(work) / path).write_text(text)
            (Path(work) / "verify.py").write_text(verifier)
            done = subprocess.run([sys.executable, "-B", "verify.py"], cwd=work,
                                  capture_output=True, timeout=60)
            assert done.returncode, f"{name}: verifier accepts the unsolved task"
    print("verifiers reject every unsolved task")


def accept_references(references):
    """A verifier that no repair can pass would make every arm look equally bad."""
    for name, (_, files, verifier) in TASKS.items():
        with tempfile.TemporaryDirectory() as work:
            for path, text in {**files, **references[name], "_verify.py": verifier}.items():
                Path(work, path).write_text(text)
            done = subprocess.run([sys.executable, "-B", "_verify.py"], cwd=work, capture_output=True,
                                  text=True, timeout=60)
            assert done.returncode == 0, (name, done.stderr[-600:])
    print("verifiers accept every reference repair")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("codex", type=Path, nargs="?")
    parser.add_argument("runtime", type=Path, nargs="?")
    parser.add_argument("--output", type=Path, default=Path("benchmarks/perf/velocity-intelligence.json"))
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--stop-at", type=float, default=60,
                        help="stop once the 5-hour window reaches this used percentage")
    parser.add_argument("--suite", choices=("pilot", "hard"), default="pilot")
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=list(ARMS))
    parser.add_argument("--self-check", action="store_true")
    options = parser.parse_args()
    if options.suite == "hard":
        import benchmark_tasks_hard
        references = benchmark_tasks_hard.REFERENCE
        TASKS.clear()
        TASKS.update(benchmark_tasks_hard.TASKS)
    if options.self_check:
        if options.suite == "hard":
            accept_references(references)
        return self_check()
    engine, runtime = options.codex.resolve(), options.runtime.resolve()
    rows = []
    with tempfile.TemporaryDirectory(prefix=".velocity-bench-", dir=Path.home()) as work:
        for repeat in range(options.repeats):
            for task in TASKS:
                for arm in random.Random(f"{repeat}{task}").sample(ARMS, len(ARMS)):
                    if arm not in options.arms:
                        continue
                    if used_percent(runtime, dict(os.environ)) >= options.stop_at:
                        print("allowance ceiling reached; stopping", file=sys.stderr)
                        return
                    try:
                        row = run_arm(arm, task, runtime, engine, work)
                    except (AssertionError, StopIteration, subprocess.SubprocessError) as error:
                        row = {"arm": arm, "task": task, "passed": False,
                               "harness_error": str(error)[-600:]}
                    rows.append(dict(row, repeat=repeat))
                    options.output.write_text(json.dumps(rows, indent=1) + "\n")
                    print(json.dumps(rows[-1]), flush=True)


if __name__ == "__main__":
    main()
