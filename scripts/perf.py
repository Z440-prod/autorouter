#!/usr/bin/env python3
"""Deterministic harness-overhead measurements. No provider or model calls.

Usage: scripts/perf.py [--src DIR] [--tui BINARY] [--out FILE] [--compare BASELINE.json] [--runs N]
Everything runs against generated repositories and a throwaway state directory."""
import argparse
import json
import os
from pathlib import Path
import platform
import pty
import random
import select
import statistics
import subprocess
import sys
import tempfile
import time


def sample(values):
    values = sorted(values)
    return {"median": round(statistics.median(values), 2),
            "p95": round(values[(95 * len(values) + 99) // 100 - 1], 2),
            "min": round(values[0], 2), "max": round(values[-1], 2), "n": len(values)}


def timed(argv, runs, **kw):
    out = []
    for _ in range(runs):
        start = time.perf_counter()
        done = subprocess.run(argv, capture_output=True, **kw)
        out.append((time.perf_counter() - start) * 1000)
        if done.returncode:
            raise RuntimeError(f"{argv}: {done.stderr.decode(errors='replace')[-400:]}")
    return sample(out)


def tree(pid):
    """pid and every descendant."""
    children = {}
    for stat in Path("/proc").glob("[0-9]*/stat"):
        try:
            fields = stat.read_text().rsplit(")", 1)[1].split()
        except OSError:
            continue
        children.setdefault(int(fields[1]), []).append(int(stat.parent.name))
    found, queue = [], [pid]
    while queue:
        current = queue.pop()
        found.append(current)
        queue += children.get(current, [])
    return found


def pss_mb(pid):
    total = 0
    for item in tree(pid):
        try:
            for line in Path(f"/proc/{item}/smaps_rollup").read_text().splitlines():
                if line.startswith("Pss:"):
                    total += int(line.split()[1])
        except OSError:
            pass
    return total / 1024


def cpu_ticks(pid):
    total = 0
    for item in tree(pid):
        try:
            fields = Path(f"/proc/{item}/stat").read_text().rsplit(")", 1)[1].split()
            total += int(fields[11]) + int(fields[12])
        except OSError:
            pass
    return total


def make_repo(path, files, seed=7):
    rng = random.Random(seed)
    path.mkdir(parents=True)
    words = ["parse", "route", "ledger", "token", "budget", "index", "cache", "agent", "event", "query"]
    for i in range(files):
        folder = path / f"pkg{i % 40}"
        folder.mkdir(exist_ok=True)
        body = "".join(f"def {rng.choice(words)}_{i}_{n}(value):\n    return value + {n}\n\n" for n in range(20))
        (folder / f"m{i}.py").write_text(f"from pkg{(i + 1) % 40} import m{(i + 1) % files}\n\n{body}")
    git = ["git", "-C", str(path), "-c", "user.name=perf", "-c", "user.email=perf@example.invalid"]
    subprocess.run([*git, "init", "-q"], check=True)
    subprocess.run([*git, "add", "-A"], check=True)
    subprocess.run([*git, "commit", "-qm", "synthetic"], check=True)
    return path


def service(env, cwd, runs):
    """Backend spawn to first reply, and its memory and idle CPU."""
    ready, memory, idle = [], [], []
    for run in range(runs):
        start = time.perf_counter()
        process = subprocess.Popen([sys.executable, "-m", "autorouter.fusion_service"], env=env, cwd=cwd,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        process.stdin.write(b'{"id":1,"op":"ping"}\n')
        process.stdin.flush()
        while b'"id": 1' not in (line := process.stdout.readline()) and b'"id":1' not in line:
            if not line:
                raise RuntimeError("backend exited")
        ready.append((time.perf_counter() - start) * 1000)
        memory.append(pss_mb(process.pid))
        if run == 0:
            before = cpu_ticks(process.pid)
            time.sleep(5)
            idle.append((cpu_ticks(process.pid) - before) * 1000 / os.sysconf("SC_CLK_TCK") / 5)
        process.stdin.close()
        process.kill()
        process.wait()
    return {"backend_ready_ms": sample(ready), "backend_pss_mb": sample(memory),
            "backend_idle_cpu_ms_per_s": sample(idle)}


def tui(binary, env, cwd, runs):
    """First paint and first echoed keystroke in a real pseudo-terminal."""
    paint, echo, memory = [], [], []
    for _ in range(runs):
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(cwd)
            os.environ.clear()
            os.environ.update(env, TERM="xterm-256color", COLUMNS="100", LINES="30")
            os.execv(binary, [binary])
        start, seen, painted, typed = time.perf_counter(), b"", None, None
        try:
            import fcntl, struct, termios
            fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
            while time.perf_counter() - start < 10:
                if not select.select([fd], [], [], 0.002)[0]:
                    continue
                chunk = os.read(fd, 65536)
                if b"\x1b[6n" in chunk:
                    os.write(fd, b"\x1b[1;1R")  # answer the cursor position query a real terminal would
                seen += chunk
                if painted is None and len(seen) > 200:
                    painted = (time.perf_counter() - start) * 1000
                    os.write(fd, b"\xc2\xa7")  # a character that does not occur in the interface
                elif painted is not None and b"\xc2\xa7" in seen:
                    typed = (time.perf_counter() - start) * 1000
                    break
            if typed is None:
                raise RuntimeError("the interface never echoed the keystroke")
            paint.append(painted)
            echo.append(typed)
            time.sleep(0.4)
            memory.append(pss_mb(pid))
        finally:
            for item in reversed(tree(pid)):
                try:
                    os.kill(item, 9)
                except OSError:
                    pass
            os.waitpid(pid, 0)
            os.close(fd)
    return {"tui_first_paint_ms": sample(paint), "tui_first_keystroke_ms": sample(echo),
            "tui_tree_pss_mb": sample(memory)}


def mcp(env, cwd, runs):
    lines = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18",
              "capabilities": {}, "clientInfo": {"name": "perf", "version": "1"}}},
             {"jsonrpc": "2.0", "method": "notifications/initialized"},
             {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}]
    data = "".join(json.dumps(x) + "\n" for x in lines).encode()
    return {"mcp_initialize_and_list_ms": timed([sys.executable, "-m", "autorouter.native", "fusion-mcp"], runs,
                                               input=data, env=env, cwd=cwd, timeout=30)}


IN_PROCESS = r'''
import json, sys, time
from pathlib import Path
from autorouter import fusion_agent, repo_index
from autorouter.fusion_git import Project, ref
root = Path.cwd()
def ms(fn):
    start = time.perf_counter(); fn(); return (time.perf_counter() - start) * 1000
project = Project(root, ref(root))
out = {"index_cold_ms": ms(lambda: repo_index.load(root, project)),
       "index_warm_ms": ms(lambda: repo_index.load(root, project))}
index = repo_index.load(root, project)
out["rank_ms"] = ms(lambda: repo_index.rank(index, "parse the ledger token budget cache"))
bench = fusion_agent.Workbench({"main": project}, Path(sys.argv[1]), persist=False)
out["search_ms"] = ms(lambda: bench.t_search("ledger_1999_"))
out["find_symbol_ms"] = ms(lambda: bench.t_find_symbol("query_1500"))
print(json.dumps(out))
'''


def indexing(env, work, files, runs):
    repo = make_repo(work / f"repo{files}", files)
    results = {}
    for run in range(runs):
        state = work / f"state-{files}-{run}"
        state.mkdir()
        done = subprocess.run([sys.executable, "-c", IN_PROCESS, str(work)], cwd=repo, capture_output=True,
                              env={**env, "XDG_STATE_HOME": str(state), "HOME": str(state)}, timeout=900)
        if done.returncode:
            raise RuntimeError(done.stderr.decode(errors="replace")[-600:])
        for key, value in json.loads(done.stdout).items():
            results.setdefault(f"{key}@{files}files", []).append(value)
    return {key: sample(values) for key, values in results.items()}


def main():
    here = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser()
    parser.add_argument("--src", default=str(here / "src"))
    parser.add_argument("--tui", default=str(here / "tui/target/release/autorouter-tui"))
    parser.add_argument("--out")
    parser.add_argument("--compare")
    parser.add_argument("--runs", type=int, default=9)
    parser.add_argument("--files", type=int, nargs="*", default=[200, 3000])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="autorouter-perf-") as temp:
        work = Path(temp)
        home = work / "home"
        home.mkdir()
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "PYTHONPATH": str(Path(args.src).resolve()),
               "PYTHONDONTWRITEBYTECODE": "", "XDG_STATE_HOME": str(work / "state"),
               "XDG_CONFIG_HOME": str(work / "config")}
        small = make_repo(work / "small", 20)
        metrics = {
            "python_baseline_ms": timed([sys.executable, "-c", "pass"], args.runs, env=env),
            "cli_import_ms": timed([sys.executable, "-c", "import autorouter.native"], args.runs, env=env),
            "backend_import_ms": timed([sys.executable, "-c", "import autorouter.fusion_service"], args.runs, env=env),
            "status_question_ms": timed([sys.executable, "-m", "autorouter.native", "run", "whats happening"],
                                        args.runs, env=env, cwd=small, timeout=60),
        }
        metrics.update(service(env, small, args.runs))
        metrics.update(mcp(env, small, args.runs))
        if Path(args.tui).is_file():
            metrics.update(tui(args.tui, env, small, args.runs))
        for files in args.files:
            metrics.update(indexing(env, work, files, 3 if files > 500 else args.runs))
    revision = subprocess.run(["git", "-C", str(Path(args.src).parent), "rev-parse", "--short", "HEAD"],
                              capture_output=True, text=True).stdout.strip()
    report = {"schema": 1, "revision": revision, "date": time.strftime("%Y-%m-%d"),
              "host": {"cpu": next((line.split(":")[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                                    if line.startswith("model name")), ""), "threads": os.cpu_count(),
                       "kernel": platform.release(), "python": platform.python_version()},
              "metrics": metrics}
    if args.out:
        Path(args.out).write_text(json.dumps(report, indent=1) + "\n")
    old = json.loads(Path(args.compare).read_text())["metrics"] if args.compare else {}
    for key, value in metrics.items():
        line = f"{key:34} {value['median']:>10} [{value['min']}..{value['max']}]"
        if key in old and old[key]["median"]:
            line += f"   was {old[key]['median']}  x{old[key]['median'] / max(value['median'], 1e-9):.2f}"
        print(line)


if __name__ == "__main__":
    main()
