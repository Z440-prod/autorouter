"""Local checkpoint progress. This module has no provider or inference client."""
import argparse
from collections import Counter
from contextlib import closing
import json
import os
import re
from pathlib import Path
import shutil
import sqlite3
import time
from uuid import UUID
from unicodedata import combining, east_asian_width
from statistics import median


def estimate(milestones, status, comparable=(), *, previous_total=None, elapsed=0):
    total = sum(m["weight"] for m in milestones)
    done = sum(m["weight"] for m in milestones if m["state"] == "completed")
    # Use an estimate only when the caller has a declared scope.
    percentage = round(100 * done / total) if total and status != "cancelled" else None
    if percentage == 100 and (status != "complete" or done != total):
        percentage = None
    durations = sorted(t for t in comparable if 0 < t < 86400)
    active = status in ("executing", "running", "continue")
    eta = None
    if len(durations) >= 5 and active and percentage is not None:
        low, high = durations[len(durations) // 4], durations[-1 - len(durations) // 4]
        if elapsed < high:
            eta = {"median_seconds": round(max(0, median(durations) - elapsed)),
                   "range_seconds": [round(max(0, low - elapsed)), round(high - elapsed)],
                   "confidence": "medium" if len(durations) >= 10 and low * 2 >= high else "low",
                   "observations": len(durations)}
    return {"status": status, "percentage": percentage,
            "remaining": None if percentage is None else 100-percentage,
            "scope_changed": previous_total is not None and previous_total != total,
            "eta": eta, "eta_state": "estimated" if eta else "calculating" if active else "unavailable",
            "milestones": milestones}


def route_key(route):
    decision = route.get("decision", {})
    return (decision.get("task_type"), decision.get("stage"), route.get("model"),
            route.get("effort"), route.get("speed"))


def comparable_stage_times(db, task):
    latest = (task.get("history") or [{}])[-1]
    key = route_key(latest)
    if task.get("status") != "executing" or not all(key[:4]):
        return []
    samples = []
    for (state,) in db.execute("SELECT state FROM tasks ORDER BY rowid DESC LIMIT 100"):
        other = json.loads(state)
        if other["id"] == task["id"] or other.get("status") != "complete":
            continue
        routes = [r for r in other.get("history", ()) if r.get("execution_ms") and route_key(r) == key]
        if routes:
            samples.append(routes[-1]["execution_ms"] / 1000)
    return samples


def step_kind(name):
    word = re.match(r"\s*([a-z]+)", name.lower())
    word = word[1] if word else ""
    if word in {"read", "inspect", "explore", "trace"}:
        return "read"
    if word in {"edit", "implement", "fix", "patch", "update"}:
        return "edit"
    if word in {"test", "verify", "validate"} or (word == "run" and "test" in name.lower()):
        return "test"
    return None


def observed_receipts(db, task):
    counts = Counter()
    seen = set()
    failed_tests = set()
    rows = db.execute(
        """SELECT json_extract(data,'$.threadId'), json_extract(data,'$.item.id'),
                  json_extract(data,'$.item.type'), json_extract(data,'$.item.status'),
                  json_extract(data,'$.item.exitCode'), json_extract(data,'$.item.command'),
                  json_extract(data,'$.item.commandActions'),
                  instr(COALESCE(json_extract(data,'$.item.aggregatedOutput'),''), 'Ran 0 tests')
           FROM events WHERE task=? AND kind='item/completed' ORDER BY seq DESC LIMIT 512""",
        (task["id"],),
    ).fetchall()
    for thread, identity, kind, status, exit_code, command, actions, no_tests in reversed(rows):
        if thread not in (None, task.get("thread")) or not identity or identity in seen:
            continue
        seen.add(identity)
        if kind == "fileChange" and status == "completed":
            counts["edit"] += 1
            counts["test"] = 0
        if kind != "commandExecution":
            continue
        actions = json.loads(actions) if actions else []
        command = command or ""
        if len(actions) == 1 and actions[0].get("type") == "unknown":
            command = actions[0].get("command") or command
        success = status == "completed" and exit_code == 0
        test = re.fullmatch(
            r"(?:cargo test|npm test|pnpm test|go test|pytest|python3? -m (?:pytest|unittest))"
            r"(?: [a-zA-Z0-9_./=:\-]+)*", command,
        )
        if test:
            if success and not no_tests:
                failed_tests.discard(command)
                counts["test"] += 1
            else:
                failed_tests.add(command)
                counts["test"] = 0
        elif success and actions and all(a.get("type") in {"read", "listFiles", "search"} for a in actions):
            counts["read"] += 1
    if failed_tests:
        counts["test"] = 0
    return counts


def snapshot(task, comparable=(), receipts=None):
    history = task.get("checkpoints", [])
    last = history[-1] if history else {}
    latest_route = (task.get("history") or [{}])[-1]
    status = task.get("status") or last.get("status") or "running"
    if task.get("pending_approval"):
        status = "waiting for approval"
    elif task.get("recovery_required") and status in {"running", "executing", "continue", "uncertain"}:
        status = "recovering"
    # Legacy explicit checkpoints carry a current pending scope and completed operation receipts.
    def plan(count):
        records = history[:count]
        if not records:
            return []
        done = list(dict.fromkeys(operation for record in records for operation in record.get("completed_operations", [])))
        pending = list(dict.fromkeys(records[-1].get("pending_operations", [])))
        return [{"name": operation, "state": "completed", "weight": 1}
                for operation in done if operation not in pending] + [
                    {"name": operation, "state": "pending", "weight": 1} for operation in pending]
    prior = plan(len(history)-1) if len(history)>1 else None
    started = latest_route.get("started_at")
    elapsed = max(0, time.time() - started) if started is not None else 0
    steps = plan(len(history))
    scope_size = len(steps)
    counts = Counter(receipts or {})
    # Checkpoints declare scope. Match completed operations to observed tool receipts.
    for milestone in steps:
        kind = step_kind(milestone["name"])
        milestone["weight"] = {"read": 1, "edit": 3, "test": 2}.get(kind, 0)
        if milestone["state"] == "completed":
            if counts[kind]:
                counts[kind] -= 1
            else:
                milestone["state"] = "reported"
    determinate = bool(steps) and all(step_kind(step["name"]) for step in steps)
    determinate = determinate and any(step["state"] == "completed" for step in steps)
    result = estimate(steps if determinate else [], status, comparable, elapsed=elapsed)
    result["scope_changed"] = bool(prior and (
        len(prior) != scope_size or {m["name"] for m in prior} != {m["name"] for m in steps}
        or any(m["state"] == "completed" and m["name"] in last.get("pending_operations", ()) for m in prior)
    ))
    result["milestones"] = steps
    return {"task": task["id"], "stage": task.get("stage") or last.get("next_stage"),
            "model": latest_route.get("model"), "speed": latest_route.get("speed"), **result}


def fit(text, width):
    printable = "".join(ch for ch in text if ch.isprintable())
    columns = 0
    for index, ch in enumerate(printable):
        columns += 0 if combining(ch) else 2 if east_asian_width(ch) in "WF" else 1
        if columns > width:
            return printable[:max(0, index - 1)] + ("…" if width > 0 else "")
    return printable


def eta_label(state):
    eta = state["eta"]
    prefix = "ETA" if state.get("thread") else "Stage ETA"
    if not eta:
        return f"{prefix} {state['eta_state']}"
    low, high = eta["range_seconds"]
    span = f"{low}-{high}s" if high < 60 else f"{low // 60}-{(high + 59) // 60}m"
    return f"{prefix} {span}"


def format_snapshot(state, width=78, *, ascii_only=False):
    pct = state["percentage"]
    sep, mark, full, empty = (" | ", "*", "#", "-") if ascii_only else (" · ", "◈", "█", "░")
    bar = "" if pct is None or width < 60 else " " + full*(pct//10) + empty*(10-pct//10)
    progress = "?" if pct is None else f"{pct}%"
    status = state["status"]
    stage = state.get("stage") if status in ("running", "executing", "continue", "Working") else None
    fields = [f"{mark} Pulse {progress}{bar}", eta_label(state), stage or status,
              state.get("model"), state.get("speed"),
              "scope updated" if state["scope_changed"] else None]
    label = fit(sep.join(field for field in fields if field), width)
    return label.encode("ascii", "replace").decode("ascii") if ascii_only else label


def state_paths(state):
    return [state / "tasks.sqlite", *sorted((state / "workspaces").glob("*/tasks.sqlite"))]


def local_snapshot(state, task_id=None):
    candidates = []
    live = state / "pulse" / "live"
    # Native records are atomic and contain no user prompts, commands, paths, or tool outputs.
    for file in live.glob("*.json"):
        try:
            UUID(file.stem)
            if file.is_symlink() or file.stat().st_size > 32_768:
                continue
            result = json.loads(file.read_text())
            if (isinstance(result.get("status"), str) and "eta" in result
                    and result["thread"] == file.stem and task_id in (None, result["thread"], result["task"])):
                candidates.append((file.stat().st_mtime, None, result))
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            continue
    for file in state_paths(state):
        if not file.is_file():
            continue
        with closing(sqlite3.connect(file.resolve().as_uri() + "?mode=ro", uri=True)) as db:
            try:
                row = db.execute(
                    "SELECT e.time,t.state FROM events e JOIN tasks t ON t.id=e.task "
                    + ("WHERE e.task=? " if task_id else "") + "ORDER BY e.seq DESC LIMIT 1",
                    (task_id,) if task_id else (),
                ).fetchone()
            except sqlite3.OperationalError:
                continue
            if row:
                candidates.append((row[0], file, json.loads(row[1])))
    if not candidates:
        return None
    _, file, task = max(candidates, key=lambda entry: entry[0])
    if file is None:
        return task
    with closing(sqlite3.connect(file.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        return snapshot(task, comparable_stage_times(db, task), observed_receipts(db, task))


def revision(state):
    paths = [state / "pulse" / "live"]
    for path in state_paths(state):
        paths.extend((path, path.with_name(path.name + "-wal")))
    version = []
    for path in paths:
        try:
            stat = path.stat()
            version.append((path, stat.st_ino, stat.st_mtime_ns, stat.st_size))
        except FileNotFoundError:
            continue
    return tuple(version)


def main(argv):
    parser = argparse.ArgumentParser(prog="autorouter pulse")
    parser.add_argument("--task")
    parser.add_argument("--detail", action="store_true")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--watch", action="store_true")
    parser.add_argument("--ascii", action="store_true", dest="ascii_only")
    opts = parser.parse_args(argv)
    state = Path(os.environ.get("AUTOROUTER_HOME") or Path.home() / ".local/state/autorouter")
    previous = None
    try:
        while True:
            current = revision(state) if opts.watch else ()
            if current != previous:
                result = local_snapshot(state, opts.task)
                if result is None:
                    if not opts.watch:
                        parser.exit(1, "No local Pulse data for that task.\n")
                elif opts.json:
                    print(json.dumps(result, indent=None if opts.watch else 2), flush=True)
                else:
                    size = shutil.get_terminal_size((78, 24))
                    ascii_only = opts.ascii_only or bool(os.environ.get("AUTOROUTER_PULSE_ASCII"))
                    print(format_snapshot(result, size.columns, ascii_only=ascii_only), flush=True)
                    if opts.detail and size.columns >= 55 and size.lines >= 12:
                        eta = result["eta"]
                        print("AutoRouter Pulse")
                        print("  " + eta_label(result) + " · confidence " +
                              (eta.get("confidence", "unknown") if eta else "insufficient data"))
                        if "elapsed_seconds" in result:
                            print(f"  Elapsed {result['elapsed_seconds']}s")
                        for milestone in result["milestones"]:
                            line = f"  {milestone['state']:10} {milestone['name']}"
                            print(fit(line, size.columns))
                previous = current
            if not opts.watch:
                return
            time.sleep(1)
    except KeyboardInterrupt:
        return
