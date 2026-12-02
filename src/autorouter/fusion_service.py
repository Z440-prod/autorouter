"""Structured local backend for the Fusion terminal frontend.

Protocol: newline-delimited JSON over stdin/stdout (no network socket).
Request  {"id": N, "op": NAME, ...}      Reply {"id": N, "ok": true, "data": ...} or {"id": N, "ok": false, "error": "..."}
Events   {"event": NAME, ...}            pushed at any time (provider, task, activity, local, log)
Nothing here talks to a provider except through the existing Fusion adapters.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time

from . import __version__, local_service
from .fusion import task_path, totals
from .fusion_cli import (MODES, OBJECTIVE_DEFAULT, OBJECTIVE_HARD, PROVIDERS, STRATEGIES, config, connection, converse,
                         directory_store, intent_gate, next_steps, parser, provider_status, report, run_task)
from .fusion_preflight import contributions
from .fusion_git import repository
from .memory import SECRET
from .providers import STREAM_KINDS, ProviderError, native_binary

INTEGRATION = {
    "openai": "Codex App Server (official client, ChatGPT login)",
    "anthropic": "Native Claude Code session via MCP + skills; API only with explicit paid opt-in",
    "local": "llama.cpp loopback /v1 (managed optional worker)",
    "mock": "Offline fixtures (no inference)",
}
EFFORTS = ("none", "minimal", "low", "medium", "high", "xhigh", "max")


class Service:
    def __init__(self, out=None):
        self.out = out or sys.stdout
        self.write_lock = threading.Lock()
        self.task_thread = None
        self.current = None
        self.started = time.time()

    # ---- output -------------------------------------------------------------------------------
    def send(self, obj):
        line = json.dumps(obj, ensure_ascii=True, separators=(",", ":"))
        with self.write_lock:
            self.out.write(line + "\n")
            self.out.flush()

    def event(self, kind, /, **fields):
        self.send({"event": kind, **fields})

    # ---- helpers ------------------------------------------------------------------------------
    @staticmethod
    def snapshot(state):
        attempts = [{k: a.get(k) for k in ("node", "role", "provider", "model", "effort", "status", "usage",
                                           "seconds", "transport", "model_reason", "error", "limited", "reset")}
                    for a in state["attempts"]]
        nodes = {name: {"status": n["status"], "provider": n.get("provider"), "depends_on": n["depends_on"],
                        "files": n["files"], "objective": (n.get("objective") or "")[:300],
                        "summary": (n.get("handoff") or {}).get("summary"), "error": n.get("error")}
                 for name, n in state["nodes"].items()}
        usage = {p: totals([a for a in state["attempts"] if a["provider"] == p])
                 for p in {a["provider"] for a in state["attempts"]}}
        return {"id": state["id"], "status": state["status"], "objective": state["objective"][:500],
                "mode": state["mode"], "strategy": state["strategy"], "lead": state["lead"],
                "route": {k: v for k, v in state["route"].items() if k != "writer_scores"},
                "created": state.get("created"), "updated": state.get("updated"),
                "wall_seconds": state.get("wall_seconds"), "nodes": nodes, "attempts": attempts,
                "usage": usage, "usage_total": totals(state["attempts"]),
                "limits": state["limits"], "verify": state["verify"], "branch": state.get("branch"),
                "verification": [{"argv": r["argv"], "passed": r["passed"], "exit_code": r["exit_code"],
                                  "repository": r.get("repository", "main")}
                                 for r in state.get("verification", [])],
                "review": (state.get("review") or {}).get("status"), "error": state.get("error"),
                "allowances": state.get("allowances"), "tools": state.get("tools"), "branches": state.get("branches"),
                "unpublished": state.get("unpublished"), "uncommitted": {"main": state.get("uncommitted"), **{n: r.get("uncommitted")
                                                                    for n, r in state.get("repos", {}).items()}},
                "dirty_mode": state.get("dirty_mode"), "budget": state.get("budget"), "claude": state.get("claude"),
                "local_first": state.get("local_first_result"), "recovery": next_steps(state),
                "contributions": contributions(state, bool(native_binary("claude"))),
                "read_only": state.get("read_only"), "root": str(repository()), "changed": (state.get("integration") or {}).get("changed")}

    def emitter(self):
        def emit(state, kind, details):
            if kind == "provider-event" and details.get("kind") in STREAM_KINDS:
                # Conversation stream (assistant text, display-only reasoning summary, tool output, files):
                # kept apart from the structured task events and never stored in snapshots.
                self.send({"event": "stream", "task": state["id"], "node": details.get("node"),
                           "stream": details["kind"], "text": details.get("text"), "paths": details.get("paths")})
                return
            if kind == "pulse":
                kind = "tick"
            self.send({"event": "task", "kind": kind, "task": self.snapshot(state),
                       "details": json.loads(json.dumps(details, default=str))})
        return emit

    def options(self, req):
        argv = ["run", "--quiet", "--mode", req.get("mode", "auto")]
        for flag, key in (("--provider", "provider"), ("--model", "model"), ("--effort", "effort"),
                          ("--strategy", "strategy"), ("--review", "review"), ("--agent", "agent"),
                          ("--dirty", "dirty"), ("--budget", "budget"), ("--diagnostic", "diagnostic")):
            if req.get(key):
                argv += [flag, str(req[key])]
        for path in req.get("files", []):
            argv += ["--file", path]
        for path in req.get("context", []):
            argv += ["--context", path]
        for command in req.get("verify", []):
            argv += ["--verify", command]
        for flag, key in (("--memory", "memory"), ("--collaborate", "collaborate"), ("--plan-only", "plan_only"),
                          ("--share-relevant", "share_relevant"), ("--allow-paid", "allow_paid"),
                          ("--retry-incomplete", "retry"), ("--repair", "repair"), ("--restart", "restart"),
                          ("--migrate", "migrate"), ("--read-only", "read_only"), ("--task", "task")):
            if req.get(key):
                argv.append(flag)
        for flag, key in (("--repo", "repos"), ("--toolchain", "toolchains"), ("--verify-in", "verify_in"),
                          ("--claude", "claude")):
            for item in req.get(key, []):
                argv += [flag, item]
        for flag, key in (("--workspace", "workspace"), ("--local-first", "local_first")):
            if req.get(key):
                argv.append(flag)
        for path in req.get("spec_files", []):
            argv += ["--spec", path]
        for flag, key in (("--max-objective", "max_objective"), ("--context-bytes", "context_bytes"), ("--max-tokens", "max_tokens")):
            if req.get(key):
                argv += [flag, str(int(req[key]))]
        if req.get("graph"):
            argv += ["--graph", req["graph"]]
        if req.get("mock"):
            argv += ["--mock", req["mock"]]
        if req.get("resume"):
            argv += ["--resume", req["resume"]]
        else:
            argv.append(req["prompt"])
        options = parser().parse_args(argv)
        options.provided = {a for a in argv if a.startswith("--")}
        options.emit = self.emitter()
        return options

    # ---- operations ---------------------------------------------------------------------------
    def op_hello(self, req):
        try:
            root = str(repository())
            head = subprocess.run(["git", "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
            branch = subprocess.run(["git", "branch", "--show-current"], capture_output=True, text=True).stdout.strip()
        except (RuntimeError, OSError, subprocess.SubprocessError):
            root = head = branch = None
        return {"version": __version__, "cwd": os.getcwd(), "repository": root, "head": head or None,
                "branch": branch or None, "modes": MODES, "providers": PROVIDERS, "strategies": STRATEGIES,
                "efforts": EFFORTS, "integration": INTEGRATION, "pid": os.getpid(),
                "limits": {"objective": OBJECTIVE_DEFAULT, "objective_hard": OBJECTIVE_HARD, "context_bytes": 48_000,
                           "context_hard": 1_000_000, "tokens": 40_000}}

    def op_providers(self, req):
        names = req.get("names") or list(PROVIDERS)
        for name in names:
            threading.Thread(target=self.probe, args=(name,), daemon=True).start()
        return {"probing": names}

    def probe(self, name):
        self.event("provider", name=name, status={"connection": "probing"}, integration=INTEGRATION[name])
        started = time.monotonic()
        try:
            cfg = config()[1]
            if name == "local":
                self.event("local", status=local_service.status())
            status = provider_status(cfg, names=[name])[name]
        except Exception as error:  # a probe must never kill the service
            status = {"connection": "unavailable", "error": f"Probe failed: {type(error).__name__}"}
        status["probe_ms"] = int((time.monotonic() - started) * 1000)
        if name == "local" and status.get("connection") in {"unavailable", None}:
            status["can_start"] = bool(local_service.find_server() and local_service.preferred_model())
        self.event("provider", name=name, status=status, integration=INTEGRATION[name])

    def op_ask(self, req):
        """Intent check made before scheduling; safe while a task is running."""
        text = (req.get("prompt") or "").strip()
        if SECRET.search(text):
            raise ValueError("The message looks like it contains a credential; not sent")
        if req.get("spec_files"):
            return {"reply": None}
        return {"reply": converse(repository(), text) if text else None}

    def op_run(self, req):
        if self.task_thread and self.task_thread.is_alive():
            raise ValueError("A task is already running; interrupt it first")
        prompt = (req.get("prompt") or "").strip()
        if not prompt and not req.get("resume") and not req.get("verify") and not req.get("spec_files"):
            raise ValueError("Empty objective")
        if SECRET.search(prompt):
            raise ValueError("The objective looks like it contains a credential; not sent")
        options = self.options(req)
        # Sticky interface settings (files, checks) never turn a question into a task.
        if not req.get("resume") and not req.get("task") and prompt and not req.get("spec_files"):
            kind_only = parser().parse_args(["run", "--", prompt])
            reply = intent_gate(repository(), kind_only)
            if reply:
                self.event("task-result", result=None, error=None, reply=reply)  # every run request ends in one
                return {"started": False, "reply": reply}
            if kind_only.read_only and not req.get("files"):
                options.read_only = True
        self.send({"event": "log", "level": "info", "text": "task starting"})
        self.ensure_local(req)

        def work():
            try:
                root = repository()
                store = directory_store(root)
                with closing(store.db):
                    result = run_task(root, store, config()[1], options)
                self.event("task-result", result={k: result[k] for k in ("id", "status", "strategy")
                                                  if k in result}, error=result.get("error"),
                           branch=result.get("branch"))
            except (ProviderError, ValueError, RuntimeError, OSError) as error:
                self.event("task-result", result=None, error=str(error), limited=getattr(error, "limited", False))
            except BaseException as error:  # reported, never crashes the harness
                self.event("task-result", result=None, error=f"{type(error).__name__}: {error}")
            finally:
                self.current = None
        self.task_thread = threading.Thread(target=work, daemon=True, name="fusion-task")
        self.task_thread.start()
        return {"started": True}

    def ensure_local(self, req):
        """Start the optional local worker only when this task could route to it; never twice, never a download."""
        cfg = config()[1]
        wants = req.get("provider") == "local" or (not req.get("provider") and not req.get("mock") and cfg.get("local"))
        if not wants or (req.get("resume") and not req.get("restart")) or "local" in cfg.get("disabled", []):
            return
        st = local_service.status()
        if st["state"] == "ready":
            return
        self.event("local", status=st, busy="start")
        try:
            result = local_service.start()
            if result.get("endpoint"):
                path, cfg = config()
                connection(parser().parse_args(["connect", "local", "--url", result["endpoint"]]), path, cfg)
            self.event("local", status=result)
        except (ValueError, OSError) as error:
            self.event("local", status=local_service.status(), error=str(error))

    def op_logs(self, req):
        root = repository()
        directory = task_path(root, req["task"])
        out = []
        for path in sorted(directory.glob("verify-*.log"))[:6]:
            out.append({"name": path.name, "tail": path.read_text(errors="replace")[-3000:]})
        return out

    def op_control(self, req):
        """Interrupt a single worker (node) or every active worker of a task without ending the harness."""
        root = repository()
        store = directory_store(root)
        with closing(store.db):
            state = store.get(req["task"])
        action = req.get("operation", "cancel")
        if action not in {"pause", "cancel", "redirect"}:
            raise ValueError("Unknown operation")
        text = req.get("text", "")
        if action == "redirect" and (not 0 < len(text) <= 1200 or SECRET.search(text)):
            raise ValueError("Supply a bounded redirect without credentials")
        active = [a for a in state["attempts"] if a["status"] == "active"
                  and (not req.get("node") or a["node"] == req["node"])]
        if not active:
            raise ValueError("No active worker matches")
        from .hosts import atomic
        directory = task_path(root, req["task"])
        for a in active:
            atomic(directory / f"control-{a['node']}.json",
                   json.dumps({"action": action, "text": text, "generation": a["generation"]}).encode())
        return {"queued": action, "nodes": [a["node"] for a in active]}

    def op_history(self, req):
        root = repository()
        store = directory_store(root)
        with closing(store.db) as db:
            rows = db.execute("SELECT state FROM tasks ORDER BY rowid DESC LIMIT ?", (int(req.get("limit", 30)),))
            return [self.snapshot(json.loads(r[0])) for r in rows]

    def op_task(self, req):
        root = repository()
        store = directory_store(root)
        with closing(store.db):
            state = store.get(req["task"])
            events = [dict(r) for r in store.db.execute(
                "SELECT seq,time,kind FROM events WHERE task=? ORDER BY seq DESC LIMIT 200", (req["task"],))]
        return {"task": self.snapshot(state), "events": list(reversed(events)),
                "report": report(state)["usage_total"]}

    def op_diff(self, req):
        root = repository()
        store = directory_store(root)
        with closing(store.db):
            state = store.get(req["task"])
        branch = state.get("branch")
        if not branch:
            return {"text": "", "note": "This task has not published a verified branch."}
        out = subprocess.run(["git", "-C", str(root), "diff", "--no-color", "--no-ext-diff",
                              state["base"], branch], capture_output=True, timeout=20)
        text = out.stdout[:400_000].decode(errors="replace")
        return {"text": text, "branch": branch, "truncated": len(out.stdout) > 400_000}

    def op_working_diff(self, req):
        out = subprocess.run(["git", "diff", "--no-color", "--no-ext-diff", "HEAD"], capture_output=True, timeout=20)
        return {"text": out.stdout[:400_000].decode(errors="replace")}

    def op_memory(self, req):
        from .cli import paths
        from .memory import Memory
        state, _, conf = paths()
        memory = Memory(conf["vault"], state / "memory.sqlite", conf.get("embeddings"))
        memory.ensure_current()
        query = (req.get("query") or "").strip()
        if not query:
            return {"status": memory.status(), "matches": []}
        return {"matches": [{"path": m["path"], "excerpt": m["excerpt"][:400]}
                            for m in memory.search(query, limit=6, folder=req.get("folder", ""))]}

    def op_connect(self, req):
        name = req["provider"]
        if name not in ("local", "anthropic", "openai"):
            raise ValueError("Unknown provider")
        if name == "openai" and req.get("action") != "disconnect":
            raise ValueError("Sign in with the official client: run `codex login` in another terminal")
        ns = parser().parse_args(["disconnect" if req.get("action") == "disconnect" else "connect", name,
                                  *(["--url", req["url"]] if req.get("url") else [])])
        path, cfg = config()
        result = connection(ns, path, cfg)
        threading.Thread(target=self.probe, args=(name,), daemon=True).start()
        return result

    def op_local(self, req):
        action = req.get("action", "status")
        if action == "status":
            return local_service.status()
        if action == "capabilities":
            return local_service.capabilities()
        if action == "configure":
            return local_service.configure(**{k: req.get(k) for k in ("threads", "context", "gpu_layers",
                                                                       "idle_seconds", "port", "backend")})
        if action in ("start", "stop"):
            def work():
                try:
                    self.event("local", status=local_service.status(), busy=action)
                    if action == "start":
                        result = local_service.start()
                        if result.get("endpoint"):
                            ns = parser().parse_args(["connect", "local", "--url", result["endpoint"]])
                            path, cfg = config()
                            connection(ns, path, cfg)
                    else:
                        result = local_service.stop()
                    self.event("local", status=result)
                except (ValueError, OSError) as error:
                    self.event("local", status=local_service.status(), error=str(error))
                threading.Thread(target=self.probe, args=("local",), daemon=True).start()
            threading.Thread(target=work, daemon=True).start()
            return {"accepted": action}
        raise ValueError("Unknown local action")

    def op_assign(self, req):
        """Assign one unfinished subtask to a user-authorized native Claude Code session (nothing executes)."""
        from .fusion_mcp import Assignments
        root = repository()
        store = directory_store(root)
        with closing(store.db):
            state = store.get(req["task"])
            return Assignments(store).assign(state, req["node"], "anthropic")

    def op_assignments(self, req):
        from .fusion_mcp import Assignments
        store = directory_store(repository())
        with closing(store.db):
            return Assignments(store).rows(None, req.get("task"))

    def op_workspace(self, req):
        from . import fusion_workspace
        root = repository()
        store = directory_store(root)
        with closing(store.db) as db:
            if req.get("action"):
                fusion_workspace.update(root, req["action"], req.get("name", "main"), req.get("values", []))
            tasks = [json.loads(r[0]) for r in db.execute("SELECT state FROM tasks ORDER BY rowid DESC LIMIT 20")]
        return fusion_workspace.describe(root, tasks)

    def op_publication(self, req):
        from . import fusion_workspace
        journal = task_path(repository(), req["task"]) / "publication.json"
        if not journal.is_file():
            raise ValueError("This task has not started publication")
        action = req.get("action", "show")
        if action == "rollback":
            return fusion_workspace.rollback(journal)
        if action == "recover":
            return {"branches": fusion_workspace.recover(journal)}
        return json.loads(journal.read_text())

    def op_ping(self, req):
        return {"uptime": round(time.time() - self.started, 1)}

    # ---- loop ---------------------------------------------------------------------------------
    def handle(self, line):
        try:
            req = json.loads(line)
            op = req["op"]
            fn = getattr(self, "op_" + op.replace("-", "_"), None)
            if fn is None:
                raise ValueError("Unknown op")
            self.send({"id": req.get("id"), "ok": True, "data": fn(req)})
        except Exception as error:
            rid = None
            try:
                rid = json.loads(line).get("id")
            except Exception:
                pass
            self.send({"id": rid, "ok": False, "error": str(error) or type(error).__name__})

    def serve(self, stdin=None):
        for line in (stdin or sys.stdin):
            if line.strip():
                self.handle(line)


def main(argv=None):
    os.umask(0o077)
    Service().serve()
    return 0


if __name__ == "__main__":
    sys.exit(main())
