#!/usr/bin/env python3
"""Plain Codex against AutoRouter's AUTO routing on identical fixtures (uses plan allowance).
Usage: scripts/benchmark-front.py OUTPUT.jsonl [REPETITIONS]

C is your `codex exec` as configured; R is `autorouter exec`. Pass means the hidden check passed.
Model, effort and tokens are read from the session record each run leaves in CODEX_HOME."""
import json
import os
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

CODEX_HOME = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex"))
ARMS = {
    "C codex as configured": [str(Path.home() / ".local/bin/codex"), "exec", "--sandbox", "workspace-write", "--json"],
    "R autorouter auto": [str(Path.home() / ".local/bin/autorouter"), "exec", "--json"],
}


def write(root, name, body):
    path = Path(root) / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body)


def run(root, command):
    return subprocess.run(command, shell=True, cwd=root, capture_output=True, timeout=60).returncode == 0


def bugfix(root):
    write(root, "cart.py", "def total(items):\n    result = 0\n    for price, quantity in items:\n        result += price + quantity\n    return result\n")
    write(root, "test_cart.py", "from cart import total\nassert total([(2, 3), (5, 2)]) == 16\nprint('ok')\n")
    return "The test in test_cart.py fails. Fix the bug and confirm the test passes.", lambda _: run(root, "python3 test_cart.py")


def rename(root):
    names = ("cart", "invoice", "report", "email", "export", "admin")
    write(root, "shop/__init__.py", "")
    write(root, "shop/money.py", "def fmt_price(cents):\n    return f'${cents / 100:.2f}'\n")
    for name in names:
        write(root, f"shop/{name}.py", f"from shop.money import fmt_price\n\ndef {name}_line(cents):\n    return '{name}: ' + fmt_price(cents)\n")
    write(root, "check.py", "".join(f"from shop.{n} import {n}_line\n" for n in names)
          + "assert cart_line(150) == 'cart: $1.50'\nassert admin_line(5) == 'admin: $0.05'\nprint('ok')\n")
    check = "python3 check.py && ! grep -rn --include=*.py fmt_price shop && test $(grep -rl --include=*.py format_price shop | wc -l) -eq 7"
    return "Rename the function fmt_price to format_price everywhere and verify that check.py passes.", lambda _: run(root, check)


def investigate(root):
    for index in range(40):
        write(root, f"pkg/module_{index:02}.py", f"def helper_{index}(value):\n    return value + {index}\n\n" + "# filler\n" * 60)
    write(root, "pkg/module_17.py", "LIMIT_FACTOR = 37\n\ndef quota(users):\n    return users * LIMIT_FACTOR\n")
    write(root, "pkg/module_31.py", "from pkg.module_17 import quota\n\ndef admission(users, active):\n    return active < quota(users)\n")
    write(root, "pkg/__init__.py", "")
    return ("Which function decides admission, what constant does its limit depend on, and what is that constant's value? Answer briefly.",
            lambda answer: all(word in answer for word in ("admission", "LIMIT_FACTOR", "37")))


def clamp(root):
    for index in range(30):
        write(root, f"services/s{index:02}/config.py",
              f"NAME = 's{index:02}'\nENABLED = {index % 3 != 0}\nTIMEOUT = {40 + (index * 37) % 200}\n" + "# notes\n" * 30)
    check = ("python3 -c \"import glob,runpy\n"
             "for i,f in enumerate(sorted(glob.glob('services/*/config.py'))):\n"
             "    t=40+(i*37)%200; c=runpy.run_path(f)\n"
             "    assert c['TIMEOUT']==(min(t,100) if i%3 else t), f\"")
    return ("In every services/*/config.py where ENABLED is True and TIMEOUT is above 100, set TIMEOUT to 100. "
            "Leave all other files unchanged and verify the result.", lambda _: run(root, check))


def feature(root):
    write(root, "shop/__init__.py", "")
    write(root, "shop/model.py", "from dataclasses import dataclass\n\n@dataclass\nclass Item:\n    name: str\n    cents: int\n")
    write(root, "shop/store.py", "from shop.model import Item\n\ndef load(rows):\n    return [Item(r['name'], r['cents']) for r in rows]\n\ndef dump(items):\n    return [{'name': i.name, 'cents': i.cents} for i in items]\n")
    write(root, "shop/report.py", "def lines(items):\n    return [f'{i.name}: {i.cents}' for i in items]\n")
    write(root, "test_shop.py", "from shop import store, report\nrows=[{'name':'a','cents':5}]\nassert report.lines(store.load(rows))\nprint('ok')\n")
    check = ("python3 test_shop.py && python3 -c \"from shop import store,report; "
             "i=store.load([{'name':'a','cents':5,'quantity':3},{'name':'b','cents':2}]); "
             "assert [x.quantity for x in i]==[3,1]; assert store.dump(i)[0]['quantity']==3; "
             "assert report.lines(i)==['a x3: 15','b x1: 2']\"")
    return ("Add an integer quantity to items: default 1 when a row has none, keep it through load and dump, and make each "
            "report line '<name> x<quantity>: <cents times quantity>'. Run the existing test.", lambda _: run(root, check))


def trace(root):
    write(root, "app/__init__.py", "")
    write(root, "app/config.py", "TIMEOUT_MS = 30000\nRETRIES = 3\n")
    write(root, "app/client.py", "from app import config\n\ndef settings():\n    return {'timeout': config.TIMEOUT_MS, 'retries': config.RETRIES}\n")
    write(root, "app/retry.py", "def budget_seconds(s):\n    return s['timeout'] * (s['retries'] + 1)\n")
    write(root, "app/schedule.py", "from app.client import settings\nfrom app.retry import budget_seconds\n\ndef deadline(now_seconds):\n    return now_seconds + budget_seconds(settings())\n")
    for n in range(12):
        write(root, f"app/other_{n:02}.py", f"def f{n}(x):\n    return x * {n}\n" + "# unrelated\n" * 40)
    write(root, "test_app.py", "from app.schedule import deadline\nassert deadline(100) == 220, deadline(100)\nprint('ok')\n")
    return ("python3 test_app.py fails. Find the cause and fix it in the right layer without changing the test, "
            "then confirm it passes.", lambda _: run(root, "python3 test_app.py"))


def session(root, since):
    """Model, effort and total tokens from the records of the sessions that ran in this folder."""
    models, total = [], {}
    for path in CODEX_HOME.glob("sessions/*/*/*/*.jsonl"):
        if path.stat().st_mtime < since:
            continue
        lines = [json.loads(line) for line in path.read_text(errors="replace").splitlines()]
        if not lines or lines[0].get("payload", {}).get("cwd") != root:
            continue
        last = {}
        for item in lines:
            payload = item.get("payload") or {}
            if item.get("type") == "turn_context":
                pair = f"{payload.get('model')}/{payload.get('effort')}"
                if pair not in models:
                    models.append(pair)
            if payload.get("type") == "token_count" and payload.get("info"):
                last = payload["info"]["total_token_usage"]
        for key, value in last.items():
            total[key] = total.get(key, 0) + value
    return models, total


def call(argv, root, prompt):
    start = time.time()
    try:
        done = subprocess.run([*argv, "--", prompt], cwd=root, capture_output=True, text=True,
                              stdin=subprocess.DEVNULL, timeout=600)
        out, code, error = done.stdout, done.returncode, done.stderr[-300:]
    except subprocess.TimeoutExpired:
        out, code, error = "", 124, "timeout"
    wall = int((time.time() - start) * 1000)
    answer, commands = "", 0
    for line in out.splitlines():
        try:
            item = json.loads(line).get("item") or {}
        except ValueError:
            continue
        if item.get("type") == "agent_message":
            answer = item.get("text", "")
        # Each command is reported when it starts and again when it completes.
        commands += item.get("type") == "command_execution" and item.get("status") != "in_progress"
    models, usage = session(root, start - 2)
    return {"wall_ms": wall, "exit": code, "answer": answer, "commands": commands, "models": models,
            "input": usage.get("input_tokens", 0), "cached_input": usage.get("cached_input_tokens", 0),
            "output": usage.get("output_tokens", 0), "error": "" if code == 0 else error or out[-300:]}


def main():
    output = Path(sys.argv[1])
    repetitions = int(sys.argv[2]) if len(sys.argv) > 2 else 3
    tasks = {f.__name__: f for f in (bugfix, rename, investigate, clamp, feature, trace)}
    chosen = os.environ.get("BENCH_TASKS", " ".join(tasks)).split()
    order, rows = random.Random(1), []
    with output.open("a") as log:
        for repetition in range(repetitions):
            for name in chosen:
                for arm in order.sample(list(ARMS), len(ARMS)):
                    # Outside /tmp, which the AutoRouter sandbox profile denies.
                    root = tempfile.mkdtemp(prefix=".front-task-", dir=Path.home())
                    prompt, verify = tasks[name](root)
                    subprocess.run("git init -q && git add -A && git -c user.name=b -c user.email=b@example.invalid commit -qm i",
                                   shell=True, cwd=root, check=True)
                    got = call(ARMS[arm], root, prompt)
                    correct = got["exit"] == 0 and bool(verify(got.pop("answer")))
                    got.pop("answer", None)
                    row = {"task": name, "arm": arm, "repetition": repetition, "correct": correct, **got}
                    shutil.rmtree(root)
                    if row["exit"] and not row["output"]:
                        sys.exit("A call produced nothing; stopping so it is not counted: " + row["error"])
                    rows.append(row)
                    log.write(json.dumps(row) + "\n")
                    log.flush()
                    print(name, arm[0], correct, row["wall_ms"], row["models"], row["input"], row["cached_input"],
                          row["output"], flush=True)
    for arm in ARMS:
        mine = [row for row in rows if row["arm"] == arm]
        if mine:
            total = lambda key: sum(row[key] for row in mine)
            print(f"{arm:<24} pass {total('correct')}/{len(mine)}  median {statistics.median(r['wall_ms'] for r in mine) / 1000:.1f}s"
                  f"  input {total('input')}  cached {total('cached_input')}  output {total('output')}")


if __name__ == "__main__":
    main()
