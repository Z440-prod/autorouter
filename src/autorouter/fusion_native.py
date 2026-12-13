"""Hands an admitted task to the Rust orchestrator when it covers everything the task needs.

Opt in with AUTOROUTER_NATIVE_FUSION=1. Claude roles, read-only diagnostics, memory in one-shot workers,
local-first and the split-screen console are still executed by Python."""
import json
import os
import subprocess

from . import __version__, fusion_preflight
from .providers import native_binary

STRATEGIES = {"single", "parallel", "delegated", "consensus", "agentic"}


def unsupported(state, options, adapters, knowledge):
    """Why this task stays in Python, or None."""
    reasons = [
        (os.environ.get("AUTOROUTER_NATIVE_FUSION") != "1", "not enabled"),
        (not os.environ.get("AUTOROUTER_ROUTE_BINARY"), "no native runtime"),
        (state["strategy"] not in STRATEGIES, f"{state['strategy']} strategy"),
        (bool(knowledge) and state["strategy"] != "agentic", "memory or skills in one-shot workers"),
        (any(state.get(k) for k in ("claude", "local_first")), "Claude roles or local-first"),
        (state["strategy"] != "agentic" and any(state.get(k) for k in ("verify_repos", "repos")),
         "repository commands outside an agentic task"),
        (fusion_preflight.asks_for_claude(state["objective"]), "the objective asks for Claude"),
        (getattr(options, "split", False) or getattr(options, "emit", None) is not None, "interactive console"),
        (not set(adapters) <= {"openai", "anthropic", "local", "mock"}, "unknown provider"),
    ]
    return next((reason for applies, reason in reasons if applies), None)


def specification(name, adapter, state, options):
    spec = {"name": name, "provider": name,
            "agentic": "agentic" in getattr(adapter, "capabilities", ())}
    if name == "openai":
        spec.update(transport=options.transport, timeout=state["limits"]["request_seconds"],
                    binary=native_binary("codex"))
    elif name == "local":
        spec["url"] = adapter.url
    elif name == "mock":
        spec["fixture"] = str(options.mock.resolve())
    return spec


def execute(root, store, state, options, adapters, statuses, knowledge=()):
    """Run the task natively to its next checkpoint."""
    # A resumed task has been adjusted in memory only; the runtime reads what is stored.
    store.save(state, "admitted", {})
    request = {
        "root": str(root), "task": state["id"], "harness": __version__,
        "quiet": bool(options.quiet), "planOnly": bool(options.plan_only),
        "statuses": statuses, "knowledge": list(knowledge),
        "providers": [specification(name, adapter, state, options) for name, adapter in adapters.items()],
    }
    process = subprocess.Popen([os.environ["AUTOROUTER_ROUTE_BINARY"], "fusion-execute"],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        process.stdin.write(json.dumps(request))
        process.stdin.close()
        while True:
            try:
                output = process.stdout.read()
                process.wait()
                break
            except KeyboardInterrupt:
                continue  # the terminal signals both; the runtime checkpoints the task and exits
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=30)
        process.stdout.close()
    if process.returncode:
        raise RuntimeError("The native orchestrator could not execute the task")
    json.loads(output)
