"""Single-terminal entry point and local administrative controls for Fusion."""

import argparse
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import shlex
import shutil
import sqlite3
import subprocess
import sys
import time

from . import fusion_intent, fusion_preflight, fusion_toolchain, fusion_workspace
from .fusion import (AGENT_LIMITS, BUDGETS, CLAUDE_ROLES, UNRESTRICTED, Run, accounted, lock, new_state, scoped, source_context,
                     task_intent, task_path, totals)
from .fusion_git import repository, ref, verification_argv
from .hosts import atomic
from .memory import SECRET
from .providers import STREAM_KINDS
from . import fusion_native, providers_native
from .providers import Codex, Mock, ProviderError, codex_env, native_binary
from .fusion_policy import FusionStore, classify, load_policy
from .universal import state_root, workspace_dir


MODES = ("eco", "auto", "turbo", "deep", "manual")
OBJECTIVE_DEFAULT = 262_144   # bytes; the old fixed 6000 was an unconfigurable guard (see compose_objective)
OBJECTIVE_HARD = 1_048_576
PROVIDERS = ("openai", "anthropic", "local", "mock")
STRATEGIES = ("single", "delegated", "parallel", "consensus")  # "agentic" is selected by --agent


def parser():
    cli = argparse.ArgumentParser(prog="autorouter")
    cmds = cli.add_subparsers(dest="action", required=True)
    for name in ("providers", "status", "doctor", "fusion-history"):
        sub = cmds.add_parser(name)
        if name == "status":
            sub.add_argument("--task")
    connect = cmds.add_parser("connect")
    connect.add_argument("provider", choices=PROVIDERS[:-1])
    connect.add_argument("--api", action="store_true")
    connect.add_argument("--allow-paid", action="store_true")
    connect.add_argument("--url")
    disconnect = cmds.add_parser("disconnect")
    disconnect.add_argument("provider", choices=PROVIDERS[:-1], nargs="?", default="openai")
    disconnect.add_argument("--logout", action="store_true")
    cmds.add_parser("remember").add_argument("task")
    handoff = cmds.add_parser("handoff")
    handoff.add_argument("provider", choices=("anthropic",))
    handoff.add_argument("task")
    handoff.add_argument("--node")
    handoff.add_argument("--result", type=Path, help="Import a reviewed manual Claude Code handoff")
    handoff.add_argument("--out", type=Path, help="Write the export packet to a new private file")
    handoff.add_argument("--continue", dest="cont", action="store_true",
                         help="After a successful import, resume the parent task")
    control = cmds.add_parser("control")
    control.add_argument("task")
    control.add_argument("node")
    control.add_argument("operation", choices=("pause", "cancel", "redirect"))
    control.add_argument("text", nargs="?", default="")
    chain = cmds.add_parser("toolchain", description="Named read-only toolchain profiles")
    chain.add_argument("operation", choices=("list", "save", "remove", "suggest", "check"))
    chain.add_argument("items", nargs="*", help="save NAME SPEC... | remove NAME | check SPEC... | suggest [REPO]")
    space = cmds.add_parser("fusion-workspace", description="Repositories, toolchains and commands for this project")
    space.add_argument("operation", choices=("show", "add-repo", "remove-repo", "toolchain", "verify", "dirty"))
    space.add_argument("items", nargs=argparse.REMAINDER, help="add-repo NAME PATH | remove-repo NAME | toolchain NAME SPEC... | "
                                                "verify NAME COMMAND... | dirty ask|committed|snapshot")
    journal = cmds.add_parser("publication", description="Inspect or recover a task's publication journal")
    journal.add_argument("task")
    journal.add_argument("operation", nargs="?", choices=("show", "recover", "rollback"), default="show")
    run = cmds.add_parser("run", description="Run a managed engineering task against committed Git content")
    run.add_argument("prompt", nargs="*")
    run.add_argument("--mode", choices=MODES, default="auto")
    run.add_argument("--provider", choices=PROVIDERS)
    run.add_argument("--collaborate-with", choices=PROVIDERS)
    run.add_argument("--collaborate", action="store_true")
    run.add_argument("--strategy", choices=STRATEGIES)
    run.add_argument("--model")
    run.add_argument("--effort", choices=("none", "minimal", "low", "medium", "high", "xhigh", "max"))
    run.add_argument("--policy", type=Path, help="Local JSON routing preferences and phase budgets")
    run.add_argument("--review", default="auto", choices=("auto", "off", "same", *PROVIDERS))
    run.add_argument("--full-context", action="store_true", help="Keep full read-only context for comparison")
    run.add_argument("--peer-model")
    run.add_argument("--transport", choices=("app-server", "exec"), default="app-server")
    run.add_argument("--allow-paid", action="store_true")
    run.add_argument("--mock", type=Path, help="Operator-supplied offline fixture")
    run.add_argument("--graph", type=Path, help="Operator-supplied task graph JSON")
    run.add_argument("--file", action="append", default=[], help="A path workers may edit")
    run.add_argument("--context", action="append", default=[], help="A committed read-only context path")
    run.add_argument("--share-relevant", action="store_true", help="Share up to four lexical source matches")
    run.add_argument("--protect", action="append", default=[], help="Reserve a path for operator verification")
    run.add_argument("--verify", action="append", default=[], type=shlex.split, help="Verification argv, parsed without a shell")
    run.add_argument("--memory", action="store_true", help="Retrieve excerpts from the operator-approved workspace vault")
    run.add_argument("--skill", action="append", default=[], help="Use one explicitly approved skill by name")
    run.add_argument("--spec", "--objective-file", dest="spec", action="append", default=[], type=Path,
                     help="Attach a text specification file to the objective (kept whole, never truncated)")
    run.add_argument("--max-objective", type=int, default=OBJECTIVE_DEFAULT,
                     help=f"Largest objective in bytes (1 to {OBJECTIVE_HARD}); the context budget must also fit it")
    run.add_argument("--no-local-assist", action="store_true", help="Never consult an already-running local model for task labels")
    run.add_argument("--plan-only", action="store_true")
    run.add_argument("--agent", choices=("auto", "on", "off"), default="auto",
                     help="Repository exploration through mediated tools (auto: when no --file/--strategy is given)")
    run.add_argument("--repo", action="append", default=[], metavar="NAME=PATH",
                     help="Authorize another Git repository for this agentic task (read and candidate edits)")
    run.add_argument("--resume", metavar="TASK")
    run.add_argument("--retry-incomplete", action="store_true")
    run.add_argument("--repair", action="store_true", help="Request one repair of a failed verified candidate")
    run.add_argument("--task", action="store_true", help="Schedule the text as a task even if it reads like a question")
    run.add_argument("--restart", action="store_true", help="With --resume: start a fresh task with the same objective")
    run.add_argument("--migrate", action="store_true", help="With --resume: upgrade a compatible older checkpoint")
    run.add_argument("--read-only", action="store_true", help="Never plan or accept source changes")
    run.add_argument("--diagnostic", choices=("auto", "on", "off"), default="auto",
                     help="Read-only inspection and tests with deterministic tools only (no frontier call)")
    run.add_argument("--split", action="store_true")
    run.add_argument("--quiet", action="store_true")
    run.add_argument("--toolchain", action="append", default=[], metavar="[REPO=]SPEC",
                     help="Mount a virtualenv, directory, rust[:VERSION] or saved profile read-only for commands")
    run.add_argument("--verify-in", action="append", default=[], metavar="REPO=COMMAND",
                     help="Acceptance command run inside an additional repository")
    run.add_argument("--dirty", choices=fusion_workspace.DIRTY_MODES, default="ask",
                     help="How an agentic task treats uncommitted changes")
    run.add_argument("--workspace", action="store_true", help="Use the saved repositories, toolchains and commands")
    run.add_argument("--unrestricted", action="store_const", const="unrestricted", dest="budget",
                     help="No AutoRouter token, call, phase or duration caps; runs until done, cancelled, stuck or "
                          "stopped by a provider. Sandbox, permissions and paid-use opt-in are unchanged")
    run.add_argument("--budget", choices=(*BUDGETS, "research", "unrestricted"),
                     help="Frontier token budget profile (default follows --mode; research needs --max-tokens)")
    run.add_argument("--claude", action="append", default=[], choices=tuple(CLAUDE_ROLES),
                     help="Add a subtask for your own Claude Code session")
    run.add_argument("--local-first", action="store_true",
                     help="Experimental: try the local model first on one small verified edit")
    for flag, default, low, high in (
        ("max-calls", 6, 1, 16), ("max-tokens", 40_000, 256, 4_000_000),
        ("max-seconds", 450, 1, 7200), ("request-seconds", 120, 1, 1800),
        ("max-output", 2000, 64, 16_000), ("context-bytes", 48_000, 1024, 1_000_000),
        ("jobs", 2, 1, 3),
    ):
        def bounded(raw, minimum=low, maximum=high):
            value = int(raw)
            if not minimum <= value <= maximum:
                raise argparse.ArgumentTypeError(f"expected {minimum} to {maximum}")
            return value
        run.add_argument("--" + flag, type=bounded, default=default)
    return cli


def read_spec(path, limit):
    """Read one operator-named specification file whole. Rejects instead of truncating."""
    import hashlib
    path = Path(path).expanduser()
    if not path.is_file() or path.is_symlink() and not path.resolve().is_file():
        raise ValueError(f"Specification {path} is not a regular file")
    with path.open("rb") as stream:
        raw = stream.read(limit + 1)
    if len(raw) > limit:
        raise ValueError(f"Specification {path.name} exceeds --max-objective {limit} bytes (raise it; hard cap {OBJECTIVE_HARD})")
    try:
        text = raw.decode()
    except UnicodeDecodeError as error:
        raise ValueError(f"Specification {path.name} is not UTF-8 text") from error
    if "\x00" in text or SECRET.search(text):
        raise ValueError(f"Specification {path.name} contains binary or credential-like content")
    return text, {"name": path.name, "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}


def compose_objective(options):
    """Prompt text plus whole specification files. The 6000-byte cap existed because the objective is copied
    into every provider prompt and counted against the context budget; it is now a configurable limit
    (--max-objective) checked together with --context-bytes and --max-tokens in fusion.new_state."""
    objective = " ".join(options.prompt).strip()
    limit = getattr(options, "max_objective", OBJECTIVE_DEFAULT)
    if not 1 <= limit <= OBJECTIVE_HARD:
        raise ValueError(f"--max-objective must be 1 to {OBJECTIVE_HARD}")
    specs = []
    for item in getattr(options, "spec", []):
        text, receipt = read_spec(item, limit)
        specs.append(receipt)
        objective += f"\n\n[Specification file {receipt['name']} · sha256 {receipt['sha256'][:12]} · {receipt['bytes']} bytes]\n{text}"
    options.specs = specs
    return objective.strip()


def config():
    path = state_root().parent / "fusion-providers.json"
    try:
        data = json.loads(path.read_text())
    except FileNotFoundError:
        data = {}
    return path, data


def availability(name, cfg, options=None):
    if name in cfg.get("disabled", []):
        raise ProviderError(f"{name} is disconnected in AutoRouter")
    native = providers_native.helper()
    if name == "openai":
        build = providers_native.NativeCodex if native else Codex
        return build(transport=options.transport if options else "app-server",
                     timeout=options.request_seconds if options else 20)
    if name == "local":
        if not cfg.get("local"):
            raise ProviderError("Configure a local endpoint with autorouter connect local --url")
        return providers_native.local(cfg["local"])
    if name == "anthropic":
        if cfg.get("anthropic_api") is not True or (options and not options.allow_paid):
            raise ProviderError("Anthropic automation requires an authorized API key and explicit paid opt-in")
        return providers_native.anthropic()
    if name == "mock" and options and options.mock:
        return Mock(options.mock)
    raise ProviderError("Select an offline provider fixture with --mock")


def provider_status(cfg, *, doctor=False, names=PROVIDERS):
    items = {}
    for name in names:
        facade = None
        try:
            if name == "anthropic" and "anthropic" not in cfg.get("disabled", []) and not cfg.get("anthropic_api"):
                items[name] = {"connection": "native-handoff" if native_binary("claude") else "client-unavailable",
                               "authentication": "native user-controlled; account state unknown",
                               "models": [], "allowance": None, "automatic": False,
                               "capabilities": ["manual-handoff"], "session": "external"}
                continue
            if name == "mock":
                items[name] = {"connection": "offline-fixture-available", "authentication": None,
                               "models": [], "allowance": None, "automatic": False,
                               "capabilities": ["fixture"], "session": "idle"}
                continue
            facade = availability(name, cfg)
            items[name] = facade.status()
            if name == "anthropic":
                items[name]["automatic"] = "requires --allow-paid per task"
        except (RuntimeError, ValueError, TimeoutError, OSError, TypeError, KeyError) as error:
            items[name] = {"connection": "unavailable", "authentication": None, "models": [],
                           "allowance": None, "automatic": False,
                           "error": str(error) if isinstance(error, ProviderError) else "Provider probe failed"}
        finally:
            if facade:
                facade.close()
    if doctor:
        checks = {"git": bool(shutil.which("git")), "python": sys.version.split()[0],
                  "native_claude": bool(native_binary("claude")), "verification": "unavailable"}
        if shutil.which("bwrap"):
            from tempfile import TemporaryDirectory
            with TemporaryDirectory(prefix="autorouter-doctor-") as directory:
                try:
                    cmd = verification_argv(["true"], Path(directory), 4)
                    subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                   check=True, timeout=4)
                    checks["verification"] = "isolated"
                except (OSError, RuntimeError, subprocess.SubprocessError):
                    pass
        return {"providers": items, "checks": checks}
    return items


def connection(options, path, cfg):
    name = options.provider
    with lock(path.with_suffix(".lock")):
        path, cfg = config()
        if options.action == "disconnect":
            if options.logout:
                if name != "openai" or not native_binary("codex"):
                    raise ValueError("Use the official provider client to sign out")
                subprocess.run([native_binary("codex"), "logout"], env=codex_env(), check=True)
            cfg["disabled"] = sorted(set(cfg.get("disabled", [])) | {name})
        else:
            if name != "local" and options.url:
                raise ValueError("--url is only for local inference")
            if name != "anthropic" and (options.api or options.allow_paid):
                raise ValueError("--api and --allow-paid are only for Anthropic Console")
            if name == "openai":
                binary = native_binary("codex")
                if not binary:
                    raise ValueError("Install the official Codex CLI")
                probe = subprocess.run([binary, "login", "status"], env=codex_env(), timeout=20,
                                       capture_output=True, text=True)
                if probe.returncode or "ChatGPT" not in (probe.stdout + probe.stderr):
                    subprocess.run([binary, "login"], env=codex_env(), check=True)
            elif name == "anthropic":
                if options.api and options.allow_paid:
                    providers_native.anthropic().status()
                    cfg["anthropic_api"] = True
                elif options.api or options.allow_paid:
                    raise ValueError("Set --api and --allow-paid together for authorized paid usage")
                else:
                    print("Use the official Claude Code client and follow its native sign-in flow.")
                    print("Prepare a manual transfer with autorouter handoff anthropic TASK.")
                    cfg["anthropic_api"] = False
            else:
                if not options.url:
                    raise ValueError("Set --url to an existing literal loopback /v1 endpoint")
                adapter = providers_native.local(options.url)
                if not adapter.status()["models"]:
                    raise ValueError("Local endpoint has no eligible models")
                cfg["local"] = adapter.url
            cfg["disabled"] = [p for p in cfg.get("disabled", []) if p != name]
        atomic(path, json.dumps(cfg).encode())
    return {"provider": name, "state": "disconnected" if options.action == "disconnect" else "configured"}


def converse(root, text):
    """Answer a message that is not a request for work; None means schedule it. No frontier provider is touched."""
    def live(state):
        if state["status"] != "running":
            return False
        try:
            with lock(task_path(root, state["id"]) / "task.lock"):
                return False
        except ProviderError:
            return True
    return fusion_intent.answer(text, lambda: directory_store(root), live=live, steps=next_steps, totals=totals)


def intent_gate(root, options):
    """Apply the intent layer to a new run. Returns a reply, or None after adjusting options for scheduling."""
    text = " ".join(options.prompt).strip()
    if options.resume or options.task or not text or options.spec:
        return None
    # Explicit execution options show that a command line was meant to run; questions and chat never do.
    explicit = getattr(options, "provided", set()) & {"--provider", "--mode", "--max-tokens", "--budget", "--model", "--unrestricted",
                                                     "--max-calls", "--context-bytes", "--mock"}
    shaped = bool(options.file or options.verify or options.graph or options.strategy or options.plan_only
                  or options.collaborate or options.collaborate_with or options.repo or options.claude
                  or options.agent == "on" or options.read_only or options.diagnostic == "on")
    kind = fusion_intent.classify(text)
    # Explicit edit paths or acceptance commands make an unusual phrasing unambiguous; a question stays a question.
    if (shaped or explicit) and kind == "ambiguous":
        return None
    if kind == fusion_intent.INVESTIGATION and not shaped:
        options.read_only = True  # asking to look is not permission to change
    return converse(root, text)


def next_steps(state):
    used = sum(accounted(a) for a in state["attempts"] if a["provider"] != "local")
    return fusion_preflight.recovery(state, used)


def report(state):
    redacted = {k: v for k, v in state.items() if k not in {"knowledge", "graph"}}
    redacted["recovery"] = next_steps(state)
    redacted["contributions"] = fusion_preflight.contributions(state, bool(native_binary("claude")))
    redacted["usage"] = {p: totals([a for a in state["attempts"] if a["provider"] == p])
                         for p in set(a["provider"] for a in state["attempts"])}
    redacted["usage_total"] = totals(state["attempts"])
    redacted["coordination_bytes"] = sum(a["handoff_bytes"] for a in state["attempts"] if a["handoff_bytes"] > 2)
    return redacted


def printable(value):
    return "".join(ch if ch.isprintable() else " " for ch in str(value))


def fit(text, width):
    from unicodedata import combining, east_asian_width

    text = printable(text)
    columns = 0
    for index, character in enumerate(text):
        columns += 0 if combining(character) else 2 if east_asian_width(character) in "WF" else 1
        if columns > width:
            return text[:max(0, index - 1)] + "…"
    return text


def console(options):
    if getattr(options, "emit", None):
        return options.emit
    split_screen = options.split and sys.stderr.isatty() and not options.quiet
    screen_open = False

    def emit(s, event, details):
        nonlocal screen_open
        if options.quiet:
            return
        if event == "provider-event" and (details["kind"] == "dispatch" or details["kind"] in STREAM_KINDS):
            return  # the conversation stream belongs to the structured frontend, not the checkpoint log
        nodes = s.get("nodes", {})
        # Each line is a checkpoint receipt. No model text is printed into the terminal.
        elapsed = max(0, time.time() - s.get("created", time.time()))
        shape = " · ".join(f"{name} {n['status']}" for name, n in nodes.items())
        active = [a for a in s["attempts"] if a["status"] == "active"]
        tokens = totals(s["attempts"])["reported_tokens"]
        consumed = sum(v or 0 for k, v in tokens.items() if k in {"input", "output"})
        known = any(tokens[k] is not None for k in ("input", "output"))
        lead = next((a["model"] for a in reversed(s["attempts"]) if a["provider"] == s["lead"]), s["lead"])
        if split_screen:
            if event == "finished":
                if screen_open:
                    print("\x1b[?1049l", end="", file=sys.stderr, flush=True)
                    screen_open = False
                return
            try:
                width, height = os.get_terminal_size(sys.stderr.fileno())
            except OSError:
                width, height = 80, 24
            half = max(1, (width - 3) // 2)
            cells = []
            for name in ("openai", "anthropic"):
                status = [f"{a['model']} / {a['node']}" for a in active if a["provider"] == name]
                cells.append(fit(" · ".join(status) or "Idle", half).ljust(half))
            rows = [
                f"Fusion {s['id']}  {elapsed:.1f}s elapsed, remaining time not estimated  lead {printable(lead or 'deterministic')}",
                printable(s["objective"]) or "Operator verification",
                "Codex".ljust(half) + " │ Claude Code",
                " │ ".join(cells),
                "─" * width,
                f"{sum(n['status'] == 'done' for n in nodes.values())}/{len(nodes)} subtasks staged"
                f"  ·  reported tokens {consumed if known else 'unknown'}",
                *(f"{name:<14} {n['status']:<9} {n.get('provider', '')}  "
                  f"depends on {', '.join(n['depends_on']) or 'none'}" for name, n in nodes.items()),
                f"Verification  {sum(r['passed'] and r['revision'] == s.get('integration', {}).get('commit') for r in s.get('verification', []))}/{len(s['verify'])} commands passed",
                event,
            ]
            prefix = "" if screen_open else "\x1b[?1049h"
            print(prefix + "\x1b[H\x1b[2J" + "\n".join(fit(row, width) for row in rows[:height - 1]),
                  end="", file=sys.stderr, flush=True)
            screen_open = True
            return
        if options.split:
            panes = [" | ".join(f"{a['model']} / {a['node']}" for a in active if a["provider"] == p) or "idle"
                     for p in ("openai", "anthropic")]
            print(f"Codex {printable(panes[0]):<34} │ Claude {printable(panes[1])}", file=sys.stderr)
        print(f"Fusion {s['id']}  {elapsed:.1f}s elapsed  lead {printable(lead or 'deterministic')}  {event}"
              f"  tokens {consumed if known else 'unknown'}"
              f"{'  ' + shape if shape else ''}  {json.dumps(details, ensure_ascii=True)}",
              file=sys.stderr, flush=True)
    return emit


def print_result(result):
    print(f"Fusion {result['id']} · {result['status']} · {result['strategy']}")
    if result.get("error"):
        print(printable(result["error"]))
    for name, node in result["nodes"].items():
        text = node.get("handoff", {}).get("summary") or node.get("error", node["status"])
        print(printable(f"{name}  {text}"))
    for receipt in result.get("verification", []):
        label = "passed" if receipt["passed"] else "failed"
        print(printable(f"{label}  {shlex.join(receipt['argv'])} (exit {receipt['exit_code']})"))
    for name, branch in (result.get("branches") or ({"main": result["branch"]} if result.get("branch") else {})).items():
        print(f"Verified local branch {branch.removeprefix('refs/heads/')} ({name})")
    for name, count in result.get("uncommitted", {}).items():
        print(f"Note: {count} uncommitted paths in {name} were not visible to this task")
    if result.get("unpublished"):
        print(result["unpublished"])
    tokens = result["usage_total"]["reported_tokens"]
    print("Reported tokens: " + ", ".join(f"{k} {tokens[k] if tokens[k] is not None else 'unknown'}"
                                          for k in ("uncached", "cached", "output")))
    for name, text in result.get("contributions", {}).items():
        print(printable(f"{name}: {text}"))
    for step in result.get("recovery", []):
        print(printable("next: " + step))
    print("Details via autorouter status --task " + result["id"])


def candidates(options, cfg, *, include_review=True):
    if options.collaborate_with and options.collaborate_with == options.provider:
        raise ValueError("Choose a different provider for collaboration")
    if options.mode == "manual" and not options.provider:
        raise ValueError("Manual mode requires --provider")
    names = [options.provider] if options.provider else ["openai"]
    if not options.provider and options.mode == "eco" and cfg.get("local"):
        names.insert(0, "local")
    if options.collaborate_with:
        names.append(options.collaborate_with)
    elif options.provider != "mock" and (options.collaborate or (not options.provider and (
          options.strategy in {"delegated", "parallel", "consensus"}
          or (options.mode == "auto" and len(options.file) >= 3)
          or (options.mode == "turbo" and len(options.file) > 1)
          or options.mode == "deep"))):
        names.extend(p for p in ("local", "openai") if (p == "openai" or cfg.get("local")) and p not in names)
        if options.allow_paid and cfg.get("anthropic_api") and "anthropic" not in names:
            names.append("anthropic")
    if (not options.provider or getattr(options, "local_first", False)) and cfg.get("local") and "local" not in names:
        names.append("local")
    if include_review and options.review not in ("auto", "off", "same"):
        names.append(options.review)
    return list(dict.fromkeys(names))


def discover(stack, names, options, cfg):
    adapters, statuses = {}, {}
    for name in names:
        try:
            facade = availability(name, cfg, options)
            stack.callback(facade.close)
            status = facade.status()
            if not status["automatic"] or not status["models"]:
                raise ProviderError(f"{name} lacks an authorized automatic session or model")
            adapters[name], statuses[name] = facade, status
            if (name == "openai" and not options.provider and not options.collaborate and not options.collaborate_with
                    and options.mode == "auto" and options.review in {"auto", "off"} and not options.strategy
                    and len(options.file) < 3 and not options.policy and not options.local_first
                    and classify(" ".join(options.prompt), options.file)["risk"] == "ordinary"
                    and not options.resume):
                break
        except (RuntimeError, ValueError, TimeoutError, OSError, TypeError, KeyError) as error:
            if name in {options.provider, options.collaborate_with} or len(names) == 1:
                if isinstance(error, ProviderError):
                    raise
                raise ProviderError(f"{name} provider discovery failed") from error
    if names and not adapters:
        raise ProviderError("No authorized provider is available")
    return adapters, statuses


def directory_store(root):
    directory = workspace_dir(root) / "fusion"
    directory.mkdir(parents=True, mode=0o700, exist_ok=True)
    marker = directory / "root"  # lets a session in another folder be told where its handoffs wait
    if not marker.is_file():
        atomic(marker, os.fsencode(str(root)))
    return FusionStore(directory / "tasks.sqlite")


def resume_state(state, options, root=None):
    flags = getattr(options, "provided", set())
    previous = state["limits"]["tokens"]
    for argument, key in {
        "max-calls": "calls", "max-seconds": "seconds", "max-tokens": "tokens", "max-output": "output",
        "request-seconds": "request_seconds", "jobs": "jobs", "context-bytes": "context_bytes",
    }.items():
        if "--" + argument in flags:
            state["limits"][key] = getattr(options, argument.replace("-", "_"))
    if "--unrestricted" in flags or ("--budget" in flags and options.budget == "unrestricted"):
        state["limits"].update(UNRESTRICTED, unrestricted=True)
        previous = state["limits"]["tokens"]  # explicit per-phase caps no longer apply; leave them as recorded
    elif "--budget" in flags and options.budget in (*BUDGETS, "research"):
        if state["limits"].pop("unrestricted", None):
            for key in UNRESTRICTED:
                state["limits"][key] = AGENT_LIMITS[key] if key in AGENT_LIMITS else BUDGETS["auto"]
            previous = state["limits"]["tokens"]
        if "--max-tokens" not in flags and options.budget in BUDGETS:
            state["limits"]["tokens"] = BUDGETS[options.budget]
    limit = state["limits"]["tokens"]
    if limit != previous:
        # Consumed usage is untouched; explicit per-phase token caps keep their share of the task budget.
        phases = state.get("policy", {}).get("phase_tokens", {})
        for phase, value in phases.items():
            phases[phase] = value * limit // previous
    used = sum(accounted(a) for a in state["attempts"] if a["provider"] != "local")
    if options.retry_incomplete and state.get("strategy") != "diagnostic" and used >= limit:
        raise ValueError(f"The task already used {used} reported tokens of {limit}; resume with "
                         f"--max-tokens {used + 50_000} or more (/limits tokens={used + 50_000})")
    if root is not None and (options.toolchain or not state.get("toolchains")):
        specs = options.toolchain or [f"{n}={s}" for n, items in fusion_workspace.load(root)["toolchains"].items()
                                      for s in items]
        if specs:
            chosen = scoped(specs, state.get("repos", {}))
            for items in chosen.values():
                fusion_toolchain.resolve(items)
            state["toolchains"] = chosen
    if options.provider and options.provider != state["lead"] and state.get("strategy") != "diagnostic":
        if not options.retry_incomplete:
            raise ValueError("Changing providers requires --retry-incomplete")
        state["lead"] = options.provider
        state.pop("lead_thread", None)
        state["review_only"] = []
        state["providers"] = [options.provider]
        if options.collaborate_with and options.collaborate_with != options.provider:
            state["providers"].append(options.collaborate_with)
        state["model"], state["peer_model"] = options.model, options.peer_model
        state["route"]["resumed_with"] = state["providers"]
    if not options.retry_incomplete and state["status"] in {"running", "paused", "failed"}:
        raise ValueError("Use --retry-incomplete to authorize retries of unfinished calls or verification")
    if options.policy:
        state["policy"] = load_policy(options.policy)
    if "budget" in state:
        state["budget"]["limit"] = state["limits"]["tokens"]
    if options.model:
        state["model"] = options.model
    if options.effort:
        state["effort"] = options.effort
    if "--review" in flags:
        state["review_policy"] = options.review
    if "--full-context" in flags:
        state["full_context"] = options.full_context
    if options.strategy and options.strategy != state["strategy"]:
        if not options.retry_incomplete or state["nodes"] or state.get("graph"):
            raise ValueError("Strategy can only change before an unsuccessful model plan is accepted")
        if options.strategy == "consensus" and (len(state["providers"]) < 2 or state["files"]):
            raise ValueError("Consensus requires two authorized providers and a read-only task")
        state["route"]["resumed_strategy"] = options.strategy
        state["strategy"] = options.strategy
    if options.retry_incomplete:
        state["phase_epoch"] = len(state["attempts"])
        state.pop("error", None)
        for a in state["attempts"]:
            if a["status"] in {"active", "received"}:
                a["status"] = "lost"
        for node in state["nodes"].values():
            if node["status"] in {"running", "blocked"}:
                last = next((a for a in reversed(state["attempts"]) if a["node"] == node["id"]), {})
                if last.get("thread") and last.get("status") == "cancelled":
                    node["resume"], node["resume_provider"] = last["thread"], last["provider"]
                node["status"] = "pending"
                node.pop("error", None)
                node.pop("handoff", None)
    if options.repair:
        candidate = state.get("integration")
        if (not options.retry_incomplete or state.get("failed_candidate") or not candidate
                or not candidate["changed"] or state["status"] != "failed" or not any(
                    not r["passed"] and r["revision"] == candidate["commit"]
                    for r in state.get("verification", [])
                )):
            raise ValueError("One repair is available for a changed candidate that failed verification")
        state["failed_candidate"] = state.pop("integration")
        state["nodes"]["repair"] = {"id": "repair", "objective": state["objective"],
                                    "files": candidate["changed"], "depends_on": [], "status": "pending"}


def apply_workspace(root, options):
    """Merge the saved registration; anything given on the command line takes precedence."""
    saved = fusion_workspace.load(root)
    named = {item.partition("=")[0] for item in options.repo}
    options.repo = [*options.repo, *(f"{n}={p}" for n, p in saved["repos"].items() if n not in named)]
    if not options.toolchain:
        options.toolchain = [f"{n}={spec}" for n, specs in saved["toolchains"].items() for spec in specs]
    if not options.verify:
        options.verify = [shlex.split(c) for c in saved["verify"].get("main", [])]
    if not options.verify_in:
        options.verify_in = [f"{n}={c}" for n, commands in saved["verify"].items() if n != "main" for c in commands]
    if options.dirty == "ask":
        options.dirty = saved["dirty"]


def apply_budget(options, objective):
    """Open-ended work gets tool-run floors and a profile budget; constrained runs keep their small defaults."""
    provided = getattr(options, "provided", set())
    if options.budget == "unrestricted":
        if options.allow_paid:
            raise ValueError("--unrestricted cannot be combined with --allow-paid: paid usage must stay token-bounded")
        for key, value in UNRESTRICTED.items():
            setattr(options, {"calls": "max_calls", "seconds": "max_seconds", "tokens": "max_tokens"}.get(key, key), value)
        options.context_bytes = max(options.context_bytes, 1_000_000)
        options.max_objective = 1_048_576
        return
    if options.budget == "research" and "--max-tokens" not in provided:
        raise ValueError("The research budget needs an explicit --max-tokens as your authorization")
    shaped = options.file or options.graph or options.strategy or options.collaborate_with or options.collaborate
    open_ended = not (shaped or options.plan_only or options.mode == "manual")
    if not objective or options.agent == "off" or options.provider == "local" \
            or not (open_ended or options.agent == "on" or options.repo or options.claude):
        return
    for key, floor in AGENT_LIMITS.items():
        name = {"calls": "max_calls", "seconds": "max_seconds"}.get(key, key)
        if "--" + name.replace("_", "-") not in provided:
            setattr(options, name, floor)
    if "--max-tokens" not in provided:
        profile = options.budget if options.budget in BUDGETS else options.mode if options.mode in BUDGETS else "auto"
        options.max_tokens = BUDGETS[profile]


def restart_options(root, store, options):
    """Fresh-run options carrying the old task's objective and grants; anything given now takes precedence."""
    old = store.get(options.resume)
    if old["status"] in {"verified", "reported", "superseded"}:
        raise ValueError(f"Task {old['id']} is {old['status']}; there is nothing to restart")
    flags = getattr(options, "provided", set())
    fresh = argparse.Namespace(**vars(options))
    fresh.resume, fresh.restart, fresh.retry_incomplete, fresh.repair, fresh.migrate = None, False, False, False, False
    fresh.prompt, fresh.spec = [old["objective"]], []
    size = len(old["objective"].encode())
    fresh.max_objective = max(fresh.max_objective, size)
    fresh.context_bytes = max(fresh.context_bytes, size + 16_384)
    fresh.file = fresh.file or old.get("files", [])
    fresh.context = fresh.context or old.get("explicit_context", [])
    fresh.verify = fresh.verify or old.get("verify", [])
    fresh.repo = fresh.repo or [f"{n}={r['path']}" for n, r in old.get("repos", {}).items()]
    fresh.toolchain = fresh.toolchain or [f"{n}={s}" for n, items in old.get("toolchains", {}).items() for s in items]
    fresh.claude = fresh.claude or old.get("claude", [])
    if fresh.dirty == "ask" and old.get("dirty_mode") in {"snapshot", "committed"}:
        fresh.dirty = old["dirty_mode"]
    if "--max-tokens" not in flags and old.get("files"):
        fresh.max_tokens = old["limits"]["tokens"]
        fresh.provided = flags | {"--max-tokens"}
    if old["limits"].get("unrestricted") and "--budget" not in flags and "--unrestricted" not in flags:
        fresh.budget = "unrestricted"
    fresh.workspace = True
    return fresh, old


def run_task(root, store, cfg, options):
    with ExitStack() as stack:
        replaced = None
        if getattr(options, "restart", False):
            if not options.resume:
                raise ValueError("Use --restart with --resume TASK")
            stack.enter_context(lock(task_path(root, options.resume) / "task.lock"))
            options, replaced = restart_options(root, store, options)
        if options.resume:
            directory = task_path(root, options.resume)
            stack.enter_context(lock(directory / "task.lock"))
            state = store.get(options.resume)
            if state["status"] in {"verified", "reported"}:
                return report(state)
            if state["status"] == "superseded":
                raise ValueError(f"Task {state['id']} was restarted as {state['superseded_by']}; resume that one")
            fusion_preflight.require_compatible(state, options)
            if ref(root) != state.get("head", state["base"]):
                raise ValueError("Repository HEAD changed since the checkpoint")
            options.transport = state["transport"]
            resume_state(state, options, root)
            options.request_seconds = state["limits"]["request_seconds"]
            needs_providers = not state["nodes"] or any(
                n["status"] in {"pending", "running", "blocked"} for n in state["nodes"].values())
            adapters, statuses = discover(stack, state["providers"] if needs_providers else [], options, cfg)
            state["allowances"].update({p: s["allowance"] for p, s in statuses.items()})
            if needs_providers and state["providers"] and state["lead"] not in adapters:
                if options.provider or state["mode"] == "manual" or state.get("model") or state.get("effort"):
                    raise ProviderError("The pinned lead is unavailable. Select an authorized --provider to resume.")
                eligible = [p for p in adapters if p not in state.get("review_only", [])]
                if not eligible:
                    raise ProviderError("No authorized writer is available")
                state["lead"] = eligible[0]
                state.pop("lead_thread", None)
                state["route"]["resumed_with"] = [state["lead"]]
        else:
            if options.repair or options.retry_incomplete:
                raise ValueError("Use --resume with --repair or --retry-incomplete")
            objective = compose_objective(options)
            if not objective and not options.verify and sys.stdin.isatty():
                objective = input("AutoRouter> ").strip()
            if not objective and (not options.verify or options.file or options.plan_only):
                raise ValueError("Supply an engineering prompt or a standalone verification command")
            if options.plan_only and not options.strategy and not options.graph:
                options.strategy = "single" if not options.collaborate and not options.collaborate_with else "delegated"
            if options.collaborate_with:
                options.collaborate = True
            if getattr(options, "workspace", False):
                apply_workspace(root, options)
            apply_budget(options, objective)
            frontier = bool(objective) and not task_intent(objective, options)[1]
            options.eligible_writers = candidates(options, cfg, include_review=False) if frontier else []
            names = candidates(options, cfg) if frontier else []
            adapters, statuses = discover(stack, names, options, cfg)
            state = new_state(root, objective, options, adapters, statuses, store)
            directory = task_path(root, state["id"])
            stack.enter_context(lock(directory / "task.lock"))
            state["created"] = time.time()
            if replaced:
                state["restarted_from"] = {"task": replaced["id"], "reported_tokens":
                                           totals(replaced["attempts"])["reported_tokens"]}
            store.save(state, "created", {"route": state["route"]})
            if replaced:
                replaced.update(status="superseded", superseded_by=state["id"])
                store.save(replaced, "superseded", {"by": state["id"]})
        knowledge = ()
        if adapters and (state["memory"] or state["skills"]):
            knowledge = source_context(root, adapters, state["objective"][:240], state["skills"],
                                       state["limits"]["context_bytes"] // 3, include_memory=state["memory"],
                                       revision=state["base"])
        if not fusion_native.unsupported(state, options, adapters, knowledge):
            outcome = fusion_native.execute(root, store, state, options, adapters, statuses)
            state = store.get(state["id"])
            if outcome != "escalated":
                return report(state)
        Run(root, directory, store, state, adapters, statuses, console(options), knowledge).execute(options.plan_only)
        return report(state)


def project_command(options, cfg):
    root = repository()
    store = directory_store(root)
    with closing(store.db) as db:
        if options.action == "fusion-workspace":
            op, items = options.operation, options.items
            if op != "show":
                if op == "dirty":
                    fusion_workspace.update(root, op, values=items[:1])
                elif not items:
                    raise ValueError("Name the repository")
                elif op == "verify":
                    fusion_workspace.update(root, op, items[0], [" ".join(items[1:])] if items[1:] else [])
                else:
                    if op == "add-repo" and len(items) != 2:
                        raise ValueError("Use add-repo NAME PATH")
                    fusion_workspace.update(root, op, items[0], items[1:])
            tasks = [json.loads(r[0]) for r in db.execute("SELECT state FROM tasks ORDER BY rowid DESC LIMIT 20")]
            return fusion_workspace.describe(root, tasks)
        if options.action == "run":
            return run_task(root, store, cfg, options)
        if options.action == "fusion-history":
            return [report(json.loads(row[0])) for row in db.execute(
                "SELECT state FROM tasks ORDER BY rowid DESC LIMIT 20")]
        task_path(root, options.task)
        state = store.get(options.task)
        if options.action == "remember":
            from .fusion_memory import remember
            with lock(task_path(root, options.task) / "task.lock"):
                state = store.get(options.task)
                receipt = remember(root, state)
                state["memory_receipt"] = receipt
                store.save(state, "note-published", receipt)
                return receipt
        if options.action == "publication":
            journal = task_path(root, options.task) / "publication.json"
            if not journal.is_file():
                raise ValueError("This task has not started publication")
            with lock(task_path(root, options.task) / "task.lock"):
                if options.operation == "rollback":
                    return fusion_workspace.rollback(journal)
                if options.operation == "recover":
                    return {"branches": fusion_workspace.recover(journal)}
                return json.loads(journal.read_text())
        if options.action == "status":
            return report(state)
        if options.action == "handoff":
            node = state["nodes"].get(options.node) if options.node else None
            if options.node and not node:
                raise ValueError("Unknown subtask")
            if options.result:
                with options.result.open("rb") as stream:
                    raw = stream.read(260_001)
                return import_handoff(root, store, options.task, options.node, unfence(raw.decode()))
            packet = {"provider": "anthropic", "mode": "native-user-controlled",
                      "launch": "claude", "task": state["id"], "revision": state["base"],
                      "objective": node["objective"] if node else state["objective"],
                      "paths": node["files"] if node else state["files"],
                      "constraints": ["Review the checkout and approve sharing before pasting this handoff."],
                      "results": [x["handoff"]["summary"] for x in state["nodes"].values() if x["status"] == "done"],
                      "verification": [{"argv": r["argv"], "exit_code": r["exit_code"]}
                                       for r in state.get("verification", [])]}
            if node:
                directory = task_path(root, options.task)
                prompt, _ = Run(root, directory, store, state, {}, {}, lambda *_: None).worker_prompt(node)
                from .fusion_protocol import HANDOFF
                packet.update(
                    owner=f"node {node['id']} owns {node['files']}; no other path may be edited",
                    prompt=prompt, result_schema=HANDOFF,
                    acceptance=[{"argv": c} for c in state["verify"]],
                    reply_with="Reply with one JSON object matching result_schema and nothing else. "
                               "Save it to a file and run the import command.",
                    import_command=f"autorouter handoff anthropic {state['id']} --node {node['id']} "
                                   "--result RESULT.json --continue")
            if options.out:
                fd = os.open(options.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                with os.fdopen(fd, "w") as stream:
                    json.dump(packet, stream, indent=2)
                return {"written": str(options.out), "task": state["id"], "node": node["id"] if node else None}
            return packet
        attempt = next((a for a in reversed(state["attempts"]) if a["node"] == options.node
                        and a["status"] == "active"), None)
        if state["status"] != "running" or not attempt:
            raise ValueError("The selected provider task is not active")
        if options.operation == "redirect":
            if attempt["provider"] != "openai" or state["transport"] != "app-server":
                raise ValueError("Live redirection requires an active Codex App Server turn")
            if not 0 < len(options.text) <= 1200 or SECRET.search(options.text):
                raise ValueError("Supply a bounded redirect without credentials")
        directory = task_path(root, options.task)
        atomic(directory / f"control-{options.node}.json",
               json.dumps({"action": options.operation, "text": options.text,
                           "generation": attempt["generation"]}).encode())
        return {"queued": options.operation, "node": options.node}


def import_handoff(root, store, task, node_id, text, provider="anthropic-native"):
    """Validate and stage a reviewed native-session result (shared by the manual file import and MCP)."""
    directory = task_path(root, task)
    with lock(directory / "task.lock"):
        state = store.get(task)
        node = state["nodes"].get(node_id) if node_id else None
        if (not node or node["status"] not in {"pending", "blocked", "running"}
                or state["status"] in {"verified", "reported"} or ref(root) != state["base"]):
            raise ValueError("Choose an unfinished subtask at the original checkout revision")
        if any(state["nodes"][key]["status"] != "done" for key in node["depends_on"]):
            raise ValueError("The handoff still has unfinished dependencies")
        if len(text.encode()) > 260_000:
            raise ValueError("Result exceeds its size limit")
        run = Run(root, directory, store, state, {}, {}, lambda *_: None)
        _, source = run.worker_prompt(node)
        run.accept_worker(node, {"provider": provider, "model": None}, text, source)
        state.pop("error", None)
        state["status"] = "planned"
        run.save("manual-handoff", node=node["id"])
        return {"task": state["id"], "node": node["id"], "state": node["status"],
                "next": f"autorouter run --resume {state['id']}"}


def describe(name, item):
    """One honest line per provider: connection, limits and what the user can do about it."""
    state = item.get("connection")
    if name == "openai":
        windows = (item.get("allowance") or {}).get("codex") or []
        limit = ", ".join(f"{w['usedPercent']}% of {w['windowDurationMins'] // 60}h used" for w in windows
                          if isinstance(w.get("usedPercent"), (int, float)) and w.get("windowDurationMins")) or "limits not reported"
        note = ""
        if any(isinstance(w.get("usedPercent"), (int, float)) and w["usedPercent"] >= 100 for w in windows):
            note = "  RATE-LIMITED: a window is exhausted; tasks will pause until it resets"
        return f"connected ({item.get('authentication')}); {limit}{note}" if state == "connected" else \
            f"{state}: {item.get('error') or 'run codex login'}"
    if name == "anthropic":
        if state == "native-handoff":
            return ("native Claude Code only: no automated requests. Use `autorouter handoff anthropic TASK` "
                    "(usage limits are not observable)")
        if state == "client-unavailable":
            return "Claude Code not found on PATH; install it from code.claude.com, then sign in natively"
        return f"{state}: {item.get('error') or ''}".strip()
    if name == "local":
        if state == "connected":
            return "loopback endpoint ready; models: " + ", ".join(m["model"] for m in item.get("models", [])[:3])
        return "not configured (optional): scripts/start-local-llama.sh, then autorouter connect local --url http://127.0.0.1:8765/v1"
    return "offline fixtures for tests (no inference)"


def start(cfg):
    """First-run screen: providers, isolation, modes, then a plain prompt loop."""
    items = provider_status(cfg)
    iso = "isolated (bubblewrap)" if shutil.which("bwrap") else \
        "UNAVAILABLE: install bubblewrap (sudo apt install bubblewrap); managed verification stays disabled"
    print("AutoRouter Fusion\n")
    for name in ("openai", "anthropic", "local", "mock"):
        models = [m["model"] for m in items[name].get("models", [])]
        print(f"  {name:<10} {printable(describe(name, items[name]))}")
        if name == "openai" and models:
            print(f"  {'':<10} models: {', '.join(models[:6])}{' …' if len(models) > 6 else ''}")
    print(f"\n  isolation  {iso}")
    print("  modes      eco (cheapest sufficient)  auto  turbo  deep  manual")
    mode, provider = "auto", None
    print("\nType a task and press Enter. Commands: /mode NAME  /provider NAME|auto  /status  /native  /quit\n")
    while True:
        try:
            line = input(f"[{mode}{'/' + provider if provider else ''}] task> ").strip()
        except (EOFError, KeyboardInterrupt):
            print()
            return 0
        if not line:
            continue
        word, _, rest = line.partition(" ")
        if word in {"/quit", "/exit"}:
            return 0
        if word == "/native":
            return None
        if word == "/mode" and rest in MODES:
            mode = rest
        elif word == "/provider" and (rest in PROVIDERS or rest == "auto"):
            provider = None if rest == "auto" else rest
        elif word == "/status":
            main(["fusion-history"])
        elif line.startswith("/"):
            print("Unknown command")
        else:
            if subprocess.run(["git", "rev-parse", "--git-dir"], capture_output=True).returncode:
                print("Run autorouter from inside a Git repository with a committed HEAD; tasks work on committed content.")
                continue
            # The mode and provider shown in the prompt are sticky settings, not consent to run any text.
            if reply := converse(repository(), line):
                print(f"{reply['title']}\n{reply['text']}")
                continue
            args = ["run", "--mode", mode, *(["--provider", provider] if provider else []), "--task", line]
            try:
                main(args)
            except SystemExit as error:
                if error.code not in (0, None):
                    print(f"Task did not run: {error.code}".strip())
            except KeyboardInterrupt:
                print("\nCancelled; resume with autorouter run --resume TASK")


def unfence(text):
    """Accept a result wrapped in one Markdown code fence, as chat clients often produce."""
    text = text.strip()
    if text.startswith("```") and text.endswith("```") and text.count("```") == 2 and "\n" in text:
        text = text.split("\n", 1)[1].rsplit("```", 1)[0]
    return text


def toolchain_command(options):
    op, items = options.operation, options.items
    if op == "list":
        return fusion_toolchain.profiles()
    if op == "suggest":
        return {"suggested": fusion_toolchain.discover(items[0] if items else Path.cwd())}
    if not items:
        raise ValueError("Give a profile name or specification")
    if op == "check":
        found = fusion_toolchain.resolve(items)
        return {"toolchains": found.labels, "read_only_mounts": [host for host, _ in found.mounts],
                "editable_sources": found.sources}
    if op == "save" and len(items) < 2:
        raise ValueError("Use save NAME SPEC...")
    return fusion_toolchain.save_profile(items[0], items[1:] if op == "save" else [])


def main(argv):
    if argv and argv[0].startswith("--"):
        argv = ["run", *argv]
    if argv == ["start"]:
        return start(config()[1])
    cli = parser()
    options = cli.parse_args(argv)
    options.provided = {item.split("=")[0] for item in argv if item.startswith("--")}
    try:
        if options.action in {"run", "handoff", "control", "fusion-history", "remember"} and os.name != "posix":
            raise ValueError("Managed Fusion tasks require POSIX process locks")
        path, cfg = config()
        if options.action == "toolchain":
            result = toolchain_command(options)
        elif options.action in {"connect", "disconnect"}:
            result = connection(options, path, cfg)
        elif options.action == "run" and (reply := intent_gate(repository(), options)):
            if sys.stdout.isatty() and not options.quiet:
                print(f"{reply['title']}\n{reply['text']}")
            else:
                print(json.dumps(reply, indent=2))
            return 0
        elif options.action in {"providers", "doctor"} or (options.action == "status" and not options.task):
            result = provider_status(cfg, doctor=options.action == "doctor")
        else:
            result = project_command(options, cfg)
            if options.action == "handoff" and options.cont and options.result and "next" in result:
                options = cli.parse_args(["run", "--resume", options.task, "--quiet"])
                options.provided = {"--resume", "--quiet"}
                result = project_command(options, cfg)
        if options.action == "run" and sys.stdout.isatty() and not options.quiet:
            print_result(result)
        else:
            print(json.dumps(result, indent=2))
        return 2 if options.action == "run" and result["status"] in {"paused", "failed"} else 0
    except (RuntimeError, ValueError, OSError, sqlite3.Error, subprocess.SubprocessError) as error:
        cli.exit(1, f"AutoRouter Fusion: {error}\n")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
