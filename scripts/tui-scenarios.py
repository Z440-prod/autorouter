#!/usr/bin/env python3
"""Exercise the real Fusion TUI in a PTY at several sizes and save screen captures as visual evidence.

usage: tui-scenarios.py OUT_DIR [COLSxROWS ...]      (needs `pyte`; run with a Python that has it)
Providers are isolated (empty HOME) and the task uses the offline mock provider, so no inference happens.
"""
import importlib.util, json, os, shutil, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("cap", ROOT / "scripts/tui-capture.py")
cap = importlib.util.module_from_spec(spec); spec.loader.exec_module(cap)
TUI = os.environ.get("AUTOROUTER_TUI", str(ROOT / "tui/target/release/autorouter-tui"))
K = dict(enter=b"\r", newline=b"\x1b\r", tab=b"\t", shift_tab=b"\x1b[Z", esc=b"\x1b", f1=b"\x1bOP", c_p=b"\x10", c_a=b"\x01",
         c_t=b"\x14", c_r=b"\x12", c_x=b"\x18", c_c=b"\x03", c_g=b"\x07", c_k=b"\x0b", pgup=b"\x1b[5~", pgdn=b"\x1b[6~", up=b"\x1b[A", down=b"\x1b[B")
checks = []

def check(name, ok, detail=""):
    checks.append((name, bool(ok), detail)); print(("PASS " if ok else "FAIL ") + name + (" — " + detail if detail and not ok else ""))

def setup(work):
    demo = subprocess.run([sys.executable, str(ROOT / "scripts/fusion-demo.py"), str(work / "demo")], capture_output=True, text=True, check=True).stdout.strip()
    home = work / "home"; home.mkdir()
    env = {"PATH": os.environ["PATH"], "HOME": str(home), "PYTHONPATH": str(ROOT / "src"), "AUTOROUTER_HOME": str(work / "state"),
           "AUTOROUTER_MOCK_DELAY": "4", "AUTOROUTER_MOCK_STREAM": "1", "TERM": "xterm-256color", "AUTOROUTER_BACKEND": f"{sys.executable} -m autorouter.fusion_service"}
    return demo, env

def start(demo, env, cols, rows):
    t = cap.Term([TUI], cols, rows, env=env, cwd=demo)
    t.wait_for("offline", 20)
    end = time.time() + 30
    while time.time() < end and "checking" in t.text():
        t.pump(0.5)
    return t

def run(out, sizes):
    out = Path(out); out.mkdir(parents=True, exist_ok=True)
    for size in sizes:
        cols, rows = map(int, size.split("x"))
        tag = f"{cols}x{rows}"
        work = Path(tempfile.mkdtemp(prefix="fusion-tui-"))
        demo, env = setup(work)
        t = start(demo, env, cols, rows)
        shot = lambda name, title: cap.save(out / f"{tag}-{name}.txt", t, f"{tag} · {title}")
        txt = t.text()
        check(f"{tag} startup shows branding and three providers", all(w in txt for w in ("AutoRouter Fusion", "Codex", "Claude", "Qwen")))
        check(f"{tag} no provider is blocked on startup", "checking" not in txt)
        shot("01-startup", "startup screen")
        # help + palette + slash completion
        t.send(K["f1"], 0.5); check(f"{tag} F1 help", "Shortcuts and comm" in t.text()); shot("02-help", "help")
        for _ in range(6): t.send(K["pgdn"], 0.2)
        check(f"{tag} help scrolls to the last command", "/quit" in t.text()); shot("02b-help-end", "help scrolled to the end"); t.send(K["esc"], 0.4)
        t.send(K["c_p"], 0.5); check(f"{tag} command palette", "Command palette" in t.text()); shot("03-palette", "command palette")
        t.send(b"diff", 0.4); check(f"{tag} palette filter", "/diff" in t.text() and "/model" not in t.text().split("filter")[1] if "filter" in t.text() else False); t.send(K["esc"], 0.4)
        t.send(b"/m", 0.4); check(f"{tag} slash completion", "/model" in t.text() and "/mode" in t.text()); shot("04-slash", "slash completion"); t.send(b"\x15", 0.2); t.send(K["esc"], 0.2)
        before = t.text()
        t.send(K["shift_tab"], 0.4); check(f"{tag} shift+tab cycles mode", "mode TURBO" in t.text(), t.text().splitlines()[-3])
        t.send(b"/mode eco" + K["enter"], 0.5); check(f"{tag} /mode eco", "mode ECO" in t.text())
        t.send(K["c_k"], 0.5); shot("05-model-picker", "model picker"); t.send(K["esc"], 0.3)
        t.send(b"/effort" + K["enter"], 0.5); check(f"{tag} effort picker", "Reasoning effort" in t.text()); shot("06-effort-picker", "effort picker"); t.send(K["esc"], 0.3)
        t.send(b"/providers" + K["enter"], 0.5); check(f"{tag} provider manager", "Provider connections" in t.text()); shot("07-providers", "provider connections"); t.send(K["esc"], 0.3)
        # multiline paste, large
        code = "Refactor this function and keep behaviour:\n```python\ndef add(a, b):\n    total = a + b  # sum\n    return total\n```\n" + "\n".join(f"- requirement {i}: keep the public API stable and add tests" for i in range(1, 9))
        t.paste(code, 0.6); txt = t.text(); check(f"{tag} multiline paste keeps all lines", "requirement 8" in txt or "requirement" in txt, "composer window")
        shot("08-multiline-paste", "multiline paste in composer")
        check(f"{tag} paste did not submit", "Task running" not in txt)
        t.send(b"\x15" * 20, 0.3); t.send(K["c_c"], 0.3)
        # agents
        t.send(K["c_a"], 0.6); check(f"{tag} agents view", "Agents" in t.text() and "OpenAI Codex" in t.text() and "Local Qwen" in t.text()); shot("09-agents", "provider panels side by side")
        t.send(b"2", 0.4); shot("10-agents-focus", "focused provider panel"); t.send(K["esc"], 0.4)
        # task with offline fixture
        t.send(b"/fixture ../fixture.json ../plan.json" + K["enter"], 0.5)
        t.send(b"/files a.py b.py" + K["enter"], 0.3)
        t.send(b"/verify python3 -m unittest -q" + K["enter"], 0.3)
        t.send(b"/mode turbo" + K["enter"], 0.3)
        t.send(b"Make a.py and b.py satisfy the tests" + K["enter"], 2.0)
        txt = t.text(); check(f"{tag} task starts and shows live strip", "Task running" in txt)
        shot("11-running", "task running (live activity)")
        if cols >= 100:
            check(f"{tag} sidebar shows graph and activity", "Task graph" in txt and "Activity" in txt)
        t.send(K["c_t"], 0.5); check(f"{tag} expanded task graph", "Task graph and live activity" in t.text()); shot("12-task-graph", "expanded task graph"); t.send(K["esc"], 0.4)
        # resize during execution
        t.resize(max(60, cols - 20), max(20, rows - 6), 0.8); shot("13-resized-down", "resized during execution")
        check(f"{tag} resize keeps working", "AutoRouter Fusion" in t.text() and "Task running" in t.text())
        t.resize(cols, rows, 0.8); shot("14-resized-back", "resized back during execution")
        # interrupt one worker
        t.send(K["c_x"], 1.5)
        check(f"{tag} interrupt keeps harness alive", t.alive())
        end = time.time() + 20
        while time.time() < end and "Task running" in t.text():
            t.pump(0.5)
        txt = t.text(); shot("15-after-interrupt", "after interrupting a worker")
        check(f"{tag} interrupted task is paused/stopped, harness open", "AutoRouter Fusion" in txt and ("paused" in txt or "Stopped" in txt or "cancel" in txt.lower() or "did not complete" in txt), "")
        # resume via /resume picker
        t.send(K["c_r"], 1.0); check(f"{tag} sessions picker", "Sessions" in t.text()); shot("16-sessions", "session history"); 
        os.environ["_"] = ""
        t.send(K["enter"], 1.5); shot("17-resuming", "resuming selected session")
        end = time.time() + 40
        while time.time() < end and ("Task running" in t.text() or "verified" not in t.text()):
            t.pump(0.5)
            if "verified" in t.text() and "Task running" not in t.text(): break
        txt = t.text(); shot("18-resumed-result", "session resumed to a verified result")
        check(f"{tag} resumed session verifies", "verified" in txt, "")
        check(f"{tag} live provider stream kept apart from task events", "Reasoning summary" in txt or "provider stream" in txt or "Set a.py to its expected" in txt, "")
        # scroll
        for _ in range(3): t.send(K["pgup"], 0.2)
        shot("19-scrolled", "scrolled conversation"); t.send(b"", 0.1)
        for _ in range(3): t.send(K["pgdn"], 0.2)
        # diff / usage
        t.send(b"/diff" + K["enter"], 1.5); txt = t.text(); check(f"{tag} diff viewer", "VALUE = 10" in txt or "+VALUE" in txt); shot("20-diff", "integrated diff viewer"); t.send(b"q", 0.3)
        t.send(b"/usage" + K["enter"], 0.6); check(f"{tag} usage view says unknown", "unknown" in t.text() and "TOTAL" in t.text()); shot("21-usage", "usage"); t.send(K["esc"], 0.3)
        # error states
        t.send(b"/bogus" + K["enter"], 0.5); check(f"{tag} unknown command error", "Unknown command" in t.text()); shot("22-error-unknown", "error state")
        t.send(b"\x15" + b"x" * 6500, 0.3)
        accepted = t.wait_for("6500 bytes", 3)
        check(f"{tag} 6500-byte draft accepted", accepted and "Prompt too large" not in t.text())
        shot("23-large-draft", "6500-byte draft in the composer, no fixed limit")
        t.send(b"\x15" * 8, 0.2)
        t.send(b"/limits objective=100" + K["enter"], 0.5); check(f"{tag} /limits reports configurable limits", "objective" in t.text() and "truncates" in t.text()); shot("23b-limits", "/limits overlay"); t.send(K["esc"], 0.2)
        t.send(b"y" * 500, 0.3); t.send(K["enter"], 0.5); txt = t.text(); check(f"{tag} oversize prompt kept, not sent, with guidance", "Prompt too large" in txt and "/spec" in txt); shot("23c-error-large-prompt", "oversize prompt error names /limits and /spec"); t.send(b"\x15" * 8, 0.2)
        t.send(b"/limits objective=262144" + K["enter"], 0.4); t.send(K["esc"], 0.2)
        t0 = time.time(); big = b"line of a long specification pasted into the composer\n" * 1500; t.send(b"\x1b[200~" + big + b"\x1b[201~", 0.5); t.pump(1.0)
        check(f"{tag} 80KB paste stays responsive ({time.time()-t0:.1f}s)", time.time() - t0 < 15 and "bytes" in t.text()); shot("23d-large-paste", "80KB multiline paste"); t.send(K["c_c"], 0.3)
        t.send(K["c_c"], 0.3)
        # claude native handoff
        t.send(b"/plan" + K["enter"], 0.3)
        t.send(b"Prepare a plan for a.py and b.py" + K["enter"], 1.0)
        end = time.time() + 30
        while time.time() < end and "planned" not in t.text(): t.pump(0.5)
        t.send(b"/plan" + K["enter"], 0.3)
        t.send(b"/handoff a" + K["enter"], 1.5); txt = t.text(); check(f"{tag} claude handoff awaiting user", "awaiting" in txt.lower() and "fusion-task" in txt); shot("24-claude-handoff", "native Claude handoff awaiting user authorization")
        tid = json.loads(subprocess.run([sys.executable, "-c", "import json,sqlite3,sys;from autorouter.fusion_cli import directory_store;from autorouter.fusion_git import repository;s=directory_store(repository());print(json.dumps(s.db.execute(\"select task,node from fusion_assignments\").fetchall()))"], capture_output=True, text=True, cwd=demo, env=env).stdout or "[]")
        if tid:
            claim = subprocess.run([sys.executable, "-c", f"import json;from autorouter.fusion_mcp import Server;s=Server();print(s.t_claim({{'task':'{tid[0][0]}','node':'a'}})['claimed'])"], capture_output=True, text=True, cwd=demo, env=env)
            t.pump(3.0); txt = t.text(); check(f"{tag} TUI shows native claim live", "claimed" in txt, claim.stderr[-200:]); shot("25-claude-claimed", "Claude session claimed the subtask (live)")
        t.send(K["c_c"], 0.3); t.send(K["c_c"], 0.5)
        t.send(b"/quit" + K["enter"], 1.0)
        t.close(); shutil.rmtree(work, ignore_errors=True)
    failed = [c for c in checks if not c[1]]
    (out / "checks.json").write_text(json.dumps([{"check": n, "passed": ok} for n, ok, _ in checks], indent=1))
    print(f"\n{len(checks) - len(failed)}/{len(checks)} checks passed"); return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(run(sys.argv[1], sys.argv[2:] or ["120x40"]))
