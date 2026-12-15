#!/usr/bin/env python3
"""Matched 23-task suite across arms A-F. Offline mode validates fixtures only; it measures no model intelligence.

  python3 scripts/benchmark-suite.py validate                      # offline: baseline fails, reference passes
  python3 scripts/benchmark-suite.py plan                          # print the exact run matrix and call counts
  python3 scripts/benchmark-suite.py run --authorize-calls 30 --arms A,C --tasks dbg-off-by-one,feat-lru
  python3 scripts/benchmark-suite.py run --arms L --local-url http://127.0.0.1:8793/v1   # local only, no allowance
  python3 scripts/benchmark-suite.py report                        # aggregate results.jsonl (resumable)

Live runs consume ChatGPT included usage. They require --authorize-calls N (an upper bound on provider calls),
stop at the first rate-limit signal, and skip (task, arm) pairs already recorded in results.jsonl."""
import argparse
import json
import os
from pathlib import Path
import re
import runpy
import statistics
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
SUITE = ROOT / "benchmarks" / "fusion-suite"
sys.path.insert(0, str(SUITE))
from tasks import T  # noqa: E402

support = runpy.run_path(str(HERE / "benchmark-fusion.py"))
measure = support["measure"]
RESULTS = Path(os.environ.get("FUSION_BENCH_DIR", SUITE / "results")) / "results.jsonl"
ARMS = {
    "A": ("Direct Codex", 1, None),
    "B": ("Fusion Single", 1, ["--mode", "manual", "--provider", "openai", "--strategy", "single", "--review", "off"]),
    "C": ("Fusion Eco", 1, ["--mode", "eco", "--provider", "openai", "--review", "off"]),
    "D": ("Fusion Auto", 1, ["--mode", "auto", "--provider", "openai"]),
    "E": ("Codex + native Claude review (manual import)", 0, ["--mode", "manual", "--provider", "openai", "--strategy", "single", "--review", "off"]),
    "F": ("Codex + local delegation", 2, ["--provider", "openai", "--collaborate-with", "local", "--strategy", "delegated", "--review", "off"]),
    "L": ("Fusion local Qwen only", 0, ["--mode", "manual", "--provider", "local", "--strategy", "single", "--review", "off"]),
}


def git(repo, *args, out=False):
    r = subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-C", str(repo), *args], check=True,
                       capture_output=True, text=True)
    return r.stdout.strip() if out else None


def materialize(task, root, *, reference=False):
    root.mkdir(parents=True)
    git(root, "init", "-q")
    files = {**task["files"], **(task["reference"] if reference else {}), **task["oracle"]}
    for name, text in files.items():
        (root / name).write_text(text)
    git(root, "add", ".")
    git(root, "-c", "user.name=Bench", "-c", "user.email=b@localhost", "commit", "-qm", "fixture")


def oracle_command(argv, path, phase, env=None):
    try:
        result = subprocess.run(argv, cwd=path, env=env, capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as error:
        return f"{phase}_error", str(error)
    if result.returncode:
        return f"{phase}_failed", (result.stderr + result.stdout).strip()
    return "passed", ""


def iterator_check(source, mir):
    # shortcut: a recursive walk plus an unused adapter still passes; closing that needs a call-graph check.
    # shortcut: rustc's human-readable MIR format can change, update these checks if fixture validation fails after an upgrade.
    code = re.sub(r'//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"', " ", source, flags=re.S)
    if re.search(r"\b(while|loop)\b", code):
        return "evens uses a hand-written loop"
    if "index out of bounds" in mir or re.search(r" as (?:(?:std|core)::ops::)?Index(?:Mut)?<", mir):
        return "evens indexes the slice"
    calls = re.findall(r"^\s*_[0-9]+ = <(.+) as (?:(?:std|core)::iter::)?Iterator>::(\w+)", mir, re.M)
    # A `for` loop is only an adapter refactor when the adapter does the selection.
    selecting = r"\b(?:Filter|FilterMap|FlatMap)<"
    if any(method == "next" and ("Range" in receiver or not re.search(selecting, receiver))
           for receiver, method in calls):
        return "evens walks its input with an explicit loop"
    non_adapters = {"next", "next_back", "nth", "nth_back", "size_hint", "collect"}
    if not any(method not in non_adapters for _, method in calls):
        return "evens does not use iterator adapters"
    return ""


def oracle(task, path):
    """Independent scoring outside the Fusion pipeline (the verifier sandbox has no Rust toolchain)."""
    if task["lang"] != "rust":
        return oracle_command(task["verify"], path, "verification")
    with tempfile.TemporaryDirectory(prefix="oracle-", dir=path) as build:
        build = Path(build).resolve()
        env = dict(os.environ, TMPDIR=str(build), TMP=str(build), TEMP=str(build))
        refactor = task["name"] == "rs-refactor-iter"
        emit = "link,mir" if refactor else "link"
        status, details = oracle_command(
            ["rustc", "--edition", "2021", "--test", "oracle.rs", f"--emit={emit}", "--out-dir", build],
            path, "compilation", env,
        )
        if status != "passed":
            return status, details
        name, *args = task["verify"]
        status, details = oracle_command([build / name, *args], path, "verification", env)
        if refactor and status == "passed":
            details = iterator_check((path / "lib.rs").read_text(), (build / "oracle.mir").read_text())
            if details:
                return "verification_failed", details
        return status, details


def validate(options):
    bad = []
    with tempfile.TemporaryDirectory(prefix="validate-", dir=SUITE) as tmp:
        for task in T:
            base, ref = Path(tmp) / (task["name"] + "-base"), Path(tmp) / (task["name"] + "-ref")
            materialize(task, base)
            materialize(task, ref, reference=True)
            before, before_details = oracle(task, base)
            after, after_details = oracle(task, ref)
            print(f"{task['name']:<24} {task['category']:<14} {task['lang']:<7} baseline={before} reference={after}")
            if before != "verification_failed" or after != "passed":
                bad.append(task["name"])
                if before != "verification_failed" and before_details:
                    print(before_details)
                if after_details:
                    print(after_details)
    cats = sorted({t["category"] for t in T})
    print(f"{len(T)} tasks, categories: {', '.join(cats)}; invalid: {bad or 'none'}")
    return 1 if bad else 0


def selection(options):
    names = set(options.tasks.split(",")) if options.tasks else {t["name"] for t in T}
    arms = options.arms.split(",") if options.arms else list(ARMS)
    return [t for t in T if t["name"] in names], arms


def done():
    if not RESULTS.exists():
        return {}
    return {(r["task"], r["arm"]): r for r in map(json.loads, RESULTS.read_text().splitlines()) if r.get("complete")}


def plan(options):
    tasks, arms = selection(options)
    seen = done()
    todo = [(t["name"], a) for t in tasks for a in arms if (t["name"], a) not in seen]
    print(f"{len(tasks)} tasks x {len(arms)} arms = {len(tasks) * len(arms)} cells; {len(todo)} remaining")
    print("Provider calls at least:", sum(ARMS[a][1] for _, a in todo), "(retries, review and planning may add more)")
    print("Arm E stops after export: Claude review needs a user-run native session; see docs/fusion-user-guide.md")
    return 0


def codex_usage(raw):
    totals = {"input": 0, "output": 0, "cached": 0}
    for line in raw.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        usage = (event.get("usage") or (event.get("msg") or {}).get("usage")) if isinstance(event, dict) else None
        if isinstance(usage, dict) and event.get("type", "").endswith("completed"):
            totals["input"] += usage.get("input_tokens", 0)
            totals["output"] += usage.get("output_tokens", 0)
            totals["cached"] += usage.get("cached_input_tokens", 0)
    return totals


def exhausted():
    p = subprocess.run([sys.executable, "-m", "autorouter.native", "providers"], capture_output=True, text=True,
                       env={**os.environ, "PYTHONPATH": str(ROOT / "src")}, timeout=60)
    windows = (json.loads(p.stdout).get("openai", {}).get("allowance") or {}).get("codex") or []
    return any(w.get("usedPercent", 0) >= 100 for w in windows)


def run_cell(task, arm, scratch, local_url=None):
    repo = scratch / f"{task['name']}-{arm}"
    materialize(task, repo)
    env = {**os.environ, "PYTHONPATH": str(ROOT / "src"), "AUTOROUTER_HOME": str(scratch / "state")}
    if local_url and arm in {"F", "L"}:
        (scratch / "state-local").mkdir(exist_ok=True)
        env["AUTOROUTER_HOME"] = str(scratch / "state-local")
        (scratch / "state-local" / "fusion-providers.json").write_text(json.dumps({"local": local_url}))
    state_dir = Path(env["AUTOROUTER_HOME"])
    row = {"task": task["name"], "arm": arm, "category": task["category"], "lang": task["lang"],
           "scoring": task["scoring"], "strategy_label": ARMS[arm][0]}
    if arm == "A":
        raw, code, secs, rss = measure(["codex", "exec", "--json", "-C", str(repo), "--sandbox", "workspace-write",
                                        "--skip-git-repo-check", task["prompt"]], repo, env)
        usage, final = codex_usage(raw.decode(errors="replace")), repo
        row.update(provider_calls=1, tokens=usage, wall_seconds=secs, exit_code=code)
    else:
        # Same retrieval for every Fusion arm; no Qwen classification, which is measured separately.
        cmd = [sys.executable, "-m", "autorouter.native", "run", "--quiet", "--share-relevant", "--no-local-assist", *ARMS[arm][2]]
        for f in task["owned"]:
            cmd += ["--file", f]
        if task["scoring"] == "sandbox":
            cmd += ["--verify", " ".join(task["verify"])]
        raw, code, secs, rss = measure([*cmd, task["prompt"]], repo, env)
        try:
            state = json.loads(raw)
        except ValueError:
            state = {}
        total = state.get("usage_total", {})
        row.update(provider_calls=total.get("calls"), tokens=total.get("reported_tokens"), wall_seconds=secs,
                   exit_code=code, fusion_status=state.get("status"), failure=state.get("failure") or state.get("error"),
                   by_provider=state.get("usage"), effort=[a.get("effort") for a in state.get("attempts", [])],
                   models=[a.get("model") for a in state.get("attempts", [])],
                   limited=bool(total.get("rate_limited")))
        commit = (state.get("integration") or {}).get("commit")
        final = None
        if commit:
            final = scratch / f"{task['name']}-{arm}-final"
            final.mkdir()
            gits = list(state_dir.glob(f"**/fusion/{state['id']}/git"))  # holds unverified candidates too
            with subprocess.Popen(["git", "-C", str(gits[0] if gits else repo), "archive", commit], stdout=subprocess.PIPE) as a:
                subprocess.run(["tar", "-x", "-C", str(final)], stdin=a.stdout, check=True)
    status, _ = oracle(task, final) if final else ("no_candidate", "")
    row.update(independently_verified=status == "passed", verification_status=status)
    row["peak_summed_rss_kib"] = rss
    row["complete"] = not row.get("limited")
    return row


def run(options):
    tasks, arms = selection(options)
    seen = done()
    # Fusion refuses edits without a sandbox verifier, so externally scored (Rust) tasks run only in arm A.
    todo = [(t, a) for t in tasks for a in arms if (t["name"], a) not in seen and a != "E"
            and (a == "A" or t["scoring"] == "sandbox")]
    need = sum(ARMS[a][1] for _, a in todo)
    if need and (not options.authorize_calls or need > options.authorize_calls):
        print(f"Refusing: the matrix needs at least {need} provider calls. Pass --authorize-calls >= {need} "
              "or narrow --tasks/--arms. Nothing was run.")
        return 1
    if need and exhausted():
        print("Codex usage window is exhausted; nothing was run. Resume after the reset with the same command.")
        return 1
    RESULTS.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="fusion-suite-", dir=SUITE) as tmp:
        spent = 0
        for task, arm in todo:
            if ARMS[arm][1] and spent + ARMS[arm][1] > options.authorize_calls:
                print("Authorized call budget reached; stopping.")
                return 2
            row = run_cell(task, arm, Path(tmp), options.local_url)
            if arm != "L":
                spent += row.get("provider_calls") or ARMS[arm][1]  # unknown counts as the planned number
            with RESULTS.open("a") as out:
                out.write(json.dumps(row) + "\n")
            print(task["name"], arm, "verified" if row["independently_verified"] else "not verified", row["wall_seconds"], "s")
            if row.get("limited"):
                print("Rate limit or pause detected; stopping. Re-run the same command after the reset.")
                return 2
    return 0


def report(options):
    rows = list(done().values())
    for arm in ARMS:
        r = [x for x in rows if x["arm"] == arm]
        if not r:
            continue
        ok = sum(x["independently_verified"] for x in r)
        # cached is a subset of input, so it is never added again
        toks = [x["tokens"]["input"] + x["tokens"]["output"] for x in r
                if x.get("tokens") and all(isinstance(x["tokens"].get(k), int) for k in ("input", "output"))]
        print(f"{arm} {ARMS[arm][0]:<44} n={len(r):>2} verified={ok}/{len(r)} "
              f"median_wall={statistics.median(x['wall_seconds'] for x in r):.1f}s "
              f"median_tokens={statistics.median(toks) if toks else 'unknown'}")
    print("Compare arms only on tasks every arm completed; unknown token counts stay unknown.")
    return 0


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("action", choices=("validate", "plan", "run", "report"))
    p.add_argument("--tasks")
    p.add_argument("--arms")
    p.add_argument("--authorize-calls", type=int)
    p.add_argument("--local-url")
    o = p.parse_args()
    return {"validate": validate, "plan": plan, "run": run, "report": report}[o.action](o)


if __name__ == "__main__":
    sys.exit(main())
