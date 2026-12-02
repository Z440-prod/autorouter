#!/usr/bin/env python3
"""Does local Qwen beat the deterministic implementation at a bounded role? Measured, not assumed.

Roles: classify (task category), relevance (which file), extract (failing tests/error from a log),
action (next step after a failure), edit (small code fix verified by the task oracle).
A role may be enabled only if Qwen's accuracy exceeds the deterministic baseline by a margin AND its
output is schema-valid; extra latency is reported. Usage: eval-qwen-roles.py OUT.json [--gpu]"""
import json, os, re, subprocess, sys, tempfile, time, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src")); sys.path.insert(0, str(ROOT / "benchmarks/fusion-suite"))
from autorouter import repo_index                      # noqa: E402
from autorouter.fusion_policy import CATEGORIES, classify  # noqa: E402
from autorouter.fusion_plan import FAILURES, classify_failure  # noqa: E402

HOME = Path.home()
LOCAL = Path(os.environ.get("AUTOROUTER_MODELS") or HOME / ".local/share/autorouter/local")
MODEL = LOCAL / "Qwen3.5-2B-Q8_0.gguf"
CPU = next((LOCAL / "llama").glob("*/llama-server")).parent
VK = HOME / ".local/share/autorouter/llama-vulkan-b12780/llama-b12780"
PORT = 8792

CLASSIFY = [  # (objective, files, accepted primary categories) hand-labelled; half avoid category keywords
    ("The login handler lets a user reach admin pages by editing the URL", [], {"security", "bugfix"}),
    ("Make the dashboard page render faster on slow laptops", [], {"performance", "frontend"}),
    ("Write an explanation of how the scheduler retries jobs", [], {"comprehension", "documentation"}),
    ("Add a --json flag to the export command", ["export.py"], {"implementation", "terminal"}),
    ("Tests fail on CI only on Mondays, find out why", [], {"debugging", "ci", "testing"}),
    ("Split the 900-line module into smaller files without changing behaviour", [], {"refactoring"}),
    ("Document every public function in calc.py", ["calc.py"], {"documentation"}),
    ("Set up the container deployment for staging", [], {"infrastructure"}),
    ("The sum of an empty list crashes with an exception", [], {"bugfix", "debugging"}),
    ("Compare three sorting approaches and report which is fastest", [], {"research", "performance"}),
    ("Rewrite the borrow checker error handling in lib.rs", ["lib.rs"], {"rust", "refactoring", "bugfix"}),
    ("Design how plugins register themselves with the core", [], {"architecture"}),
    ("Passwords are logged in plain text in the debug output", [], {"security", "bugfix"}),
    ("Add unit tests covering the date parser edge cases", [], {"testing"}),
    ("Fix the typo in the README title", ["README.md"], {"documentation", "bugfix"}),
    ("The button is misaligned on mobile screens", [], {"frontend", "bugfix"}),
    ("Add pagination to the users endpoint", [], {"backend", "implementation"}),
    ("Why does this shell script print done even when grep fails?", [], {"comprehension", "debugging", "terminal"}),
    ("Reduce memory use when loading large CSV files", [], {"performance"}),
    ("Create a release pipeline that publishes wheels", [], {"ci", "infrastructure"}),
]
RELEVANCE = [  # (query, candidates {path: symbols}, correct path)
    ("cancel the local llama server request", {"providers.py": ["cancellable_post", "Local"], "tasks.py": ["TaskStore"], "memory.py": ["SECRET", "search"], "ui.rs": ["draw_sidebar"], "README.md": []}, "providers.py"),
    ("sidebar drawing glitch", {"providers.py": ["Local"], "ui.rs": ["draw_sidebar", "draw_rule"], "app.rs": ["submit"], "tasks.py": ["TaskStore"]}, "ui.rs"),
    ("retry budget exhausted too early", {"budget.py": ["Budget", "spend"], "render.py": ["draw"], "net.py": ["fetch"], "tests.py": []}, "budget.py"),
    ("parse the config file toml", {"config.py": ["load_config", "parse_toml"], "cli.py": ["main"], "db.py": ["connect"], "log.py": ["emit"]}, "config.py"),
    ("password hashing", {"auth.py": ["hash_password", "verify"], "views.py": ["index"], "models.py": ["User"], "util.py": ["slug"]}, "auth.py"),
    ("export report as csv", {"export.py": ["to_csv", "ExportJob"], "import.py": ["from_csv"], "views.py": ["report"], "db.py": []}, "export.py"),
    ("scrollback does not follow new output", {"composer.rs": ["Composer"], "app.rs": ["scroll_back", "on_task"], "md.rs": ["render"], "main.rs": ["main"]}, "app.rs"),
    ("markdown table wrapping", {"composer.rs": ["Composer"], "app.rs": ["submit"], "md.rs": ["render_table", "render"], "ui.rs": ["draw"]}, "md.rs"),
    ("verify submissions in sandbox", {"verify.py": ["run_verifier", "bwrap"], "ui.py": ["draw"], "store.py": ["save"], "net.py": []}, "verify.py"),
    ("rate limit reset time display", {"limits.py": ["parse_reset", "RateLimit"], "colors.py": ["theme"], "io.py": ["read"], "net.py": ["post"]}, "limits.py"),
    ("git worktree cleanup", {"git.py": ["worktree_remove", "prune"], "tasks.py": ["TaskStore"], "ui.py": []}, "git.py"),
    ("token usage totals wrong", {"usage.py": ["totals", "add_usage"], "render.py": [], "cfg.py": ["load"], "net.py": []}, "usage.py"),
]
LOGS = [  # (log, failing tests set, error type)
    ("test_add (test_calc.CalcTests.test_add) ... FAIL\nAssertionError: 3 != 4\n\nFAILED (failures=1)", {"test_add"}, "AssertionError"),
    ("FAILED tests/test_io.py::test_read - FileNotFoundError: no such file\nFAILED tests/test_io.py::test_write - PermissionError\n2 failed", {"test_read", "test_write"}, "FileNotFoundError"),
    ("running 2 tests\ntest parse_ok ... ok\ntest parse_bad ... FAILED\n\nthread 'parse_bad' panicked at 'index out of bounds'\nfailures:\n    parse_bad", {"parse_bad"}, "panicked"),
    ("ERROR: test_connect (tests.NetTests.test_connect)\nTraceback (most recent call last):\n  File \"net.py\", line 4\nTimeoutError: timed out", {"test_connect"}, "TimeoutError"),
    ("test_a ... ok\ntest_b ... ok\nOK", set(), "none"),
    ("FAIL: test_edge (test_x.T.test_edge)\nFAIL: test_empty (test_x.T.test_empty)\nAssertionError: [] != [1]\nFAILED (failures=2)", {"test_edge", "test_empty"}, "AssertionError"),
    ("E   KeyError: 'name'\nFAILED test_schema.py::test_missing_field", {"test_missing_field"}, "KeyError"),
    ("error[E0308]: mismatched types\n --> lib.rs:3:5\nerror: could not compile `x`", set(), "E0308"),
    ("ERROR: test_load (tests.T.test_load)\nImportError: cannot import name 'run'", {"test_load"}, "ImportError"),
    ("FAILED tests/test_a.py::test_one - ZeroDivisionError: division by zero\n1 failed, 4 passed", {"test_one"}, "ZeroDivisionError"),
    ("test_ok ... ok\ntest_bad ... FAIL\nAssertionError: 'a' != 'b'", {"test_bad"}, "AssertionError"),
    ("Traceback (most recent call last):\n  File \"main.py\", line 9\nValueError: invalid literal for int()", set(), "ValueError"),
]
ACTIONS = [(k, v[0]) for k, v in FAILURES.items()]
EDIT_TASKS = ["dbg-off-by-one", "dbg-mutable-default", "dbg-integer-division", "dbg-stable-sort", "dbg-cross-file"]


def ask(schema, system, user, max_tokens=160):
    body = json.dumps({"model": "q", "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}], "temperature": 0,
                       "max_tokens": max_tokens, "chat_template_kwargs": {"enable_thinking": False},
                       "response_format": {"type": "json_schema", "json_schema": {"name": "r", "schema": schema, "strict": True}}}).encode()
    t = time.time()
    r = json.load(urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{PORT}/v1/chat/completions", body, {"Content-Type": "application/json"}), timeout=180))
    try:
        return json.loads(r["choices"][0]["message"]["content"]), time.time() - t
    except ValueError:
        return None, time.time() - t


# ---- deterministic baselines ----
def det_extract(log):
    tests = set(re.findall(r"(?:FAIL(?:ED)?|ERROR)[: ]+(?:\S+::)?(test\w*)", log)) | set(re.findall(r"^test (\w+) \.\.\. FAILED", log, re.M))
    tests |= set(re.findall(r"^(test\w*) \.\.\. FAIL\b", log, re.M)) | set(re.findall(r"^\s{4}(\w+)$", log.split("failures:")[-1], re.M) if "failures:" in log else [])
    m = re.findall(r"\b(\w*(?:Error|Exception))\b|\b(E\d{4})\b|(panicked)", log)
    err = next((a or b or c for a, b, c in m), "none")
    return tests, err


def main(out, gpu):
    build = VK if gpu else CPU
    args = ["-ngl", "99"] if gpu else ["-ngl", "0"]
    srv = subprocess.Popen([str(build / "llama-server"), "-m", str(MODEL), "--host", "127.0.0.1", "--port", str(PORT), "-c", "4096", "-t", "6", *args, "--alias", "q"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env={**os.environ, "LD_LIBRARY_PATH": str(build)})
    res = {"backend": "vulkan" if gpu else "cpu", "roles": {}}
    try:
        for _ in range(200):
            try: urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=1); break
            except Exception: time.sleep(0.5)
        cats = sorted(CATEGORIES)
        # classify
        d = q = valid = 0; lat = []
        for obj, files, ok in CLASSIFY:
            d += bool(set(classify(obj, files)["labels"]) & ok)  # deterministic is generous: any overlapping label counts
            r, t = ask({"type": "object", "properties": {"category": {"enum": cats}}, "required": ["category"]},
                       "Classify the engineering task into exactly one category. Categories: " + ", ".join(cats), obj, 24)
            lat.append(t); valid += r is not None; q += bool(r and r["category"] in ok)
        res["roles"]["classify"] = {"n": len(CLASSIFY), "deterministic": d, "qwen": q, "qwen_valid": valid, "qwen_latency_s": round(sum(lat) / len(lat), 2)}
        # relevance
        d = q = valid = 0; lat = []
        for query, cands, good in RELEVANCE:
            idx = {"files": {p: {"symbols": s, "terms": {}, "imports": [], "bytes": 1} for p, s in cands.items()}}
            top = repo_index.rank(idx, query, 1)
            d += bool(top and top[0][0] == good)
            listing = "\n".join(f"{p}: {', '.join(s) or '(no symbols)'}" for p, s in cands.items())
            r, t = ask({"type": "object", "properties": {"path": {"enum": list(cands)}}, "required": ["path"]},
                       "Pick the single file most relevant to the query.", f"Query: {query}\nFiles:\n{listing}", 24)
            lat.append(t); valid += r is not None; q += bool(r and r["path"] == good)
        res["roles"]["relevance"] = {"n": len(RELEVANCE), "deterministic": d, "qwen": q, "qwen_valid": valid, "qwen_latency_s": round(sum(lat) / len(lat), 2)}
        # extract
        d = q = valid = 0; lat = []
        for log, tests, err in LOGS:
            dt, de = det_extract(log)
            d += (dt == tests and (de == err or err in de))
            r, t = ask({"type": "object", "properties": {"failing_tests": {"type": "array", "items": {"type": "string"}}, "error_type": {"type": "string"}},
                        "required": ["failing_tests", "error_type"]},
                       "Extract failing test names (function names only) and the main error type (e.g. AssertionError, E0308, panicked, or none).", log, 80)
            lat.append(t); valid += r is not None
            q += bool(r and set(r["failing_tests"]) == tests and (err in r["error_type"] or r["error_type"] in err))
        res["roles"]["extract"] = {"n": len(LOGS), "deterministic": d, "qwen": q, "qwen_valid": valid, "qwen_latency_s": round(sum(lat) / len(lat), 2)}
        # action selection: deterministic table is the specification itself
        q = 0; lat = []
        descr = "\n".join(f"{k}: {FAILURES[k][2]}" for k in FAILURES)
        for kind, action in ACTIONS:
            r, t = ask({"type": "object", "properties": {"action": {"enum": sorted({a for a, *_ in FAILURES.values()})}}, "required": ["action"]},
                       "Choose the next action for the failure.\n" + descr, f"Failure: {kind}", 24)
            lat.append(t); q += bool(r and r["action"] == action)
        res["roles"]["action"] = {"n": len(ACTIONS), "deterministic": len(ACTIONS), "qwen": q, "qwen_latency_s": round(sum(lat) / len(lat), 2),
                                  "note": "the table defines correctness; an LLM cannot exceed it"}
        # verified small edits
        from tasks import T
        import importlib.util
        spec = importlib.util.spec_from_file_location("bs", ROOT / "scripts/benchmark-suite.py"); bs = importlib.util.module_from_spec(spec)
        sys.argv = ["x"]; spec.loader.exec_module(bs)
        ok = 0; rows = []; lat = []
        for task in [t for t in T if t["name"] in EDIT_TASKS]:
            with tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp) / "r"; bs.materialize(task, work)
                name = task["owned"][0]; src = (work / name).read_text()
                r, t = ask({"type": "object", "properties": {"content": {"type": "string"}}, "required": ["content"]},
                           "Return the complete corrected file content. Change only what the task requires.",
                           f"Task: {task['prompt']}\nFile {name}:\n{src}", 300)
                lat.append(t)
                passed = False
                if r and len(task["owned"]) == 1:
                    (work / name).write_text(r["content"]); passed = bs.oracle(task, work)
                ok += passed; rows.append({"task": task["name"], "passed": passed, "multi_file": len(task["owned"]) > 1})
        res["roles"]["edit"] = {"n": len(rows), "deterministic": 0, "qwen": ok, "qwen_latency_s": round(sum(lat) / len(lat), 2), "tasks": rows}
    finally:
        srv.terminate(); srv.wait()
    Path(out).write_text(json.dumps(res, indent=1)); print(json.dumps({k: {a: b for a, b in v.items() if a != "tasks"} for k, v in res["roles"].items()}, indent=1))


if __name__ == "__main__":
    main(sys.argv[1], "--gpu" in sys.argv)
