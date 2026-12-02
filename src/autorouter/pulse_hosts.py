"""Observe supported host hooks without returning prompt context or tool policy."""
import argparse
import json
import os
from pathlib import Path
import sys
import time
from uuid import NAMESPACE_URL, uuid5

from .pulse import format_snapshot
from .universal import profile, state_root
from .hosts import atomic

EVENTS = {
    "claude-code": {
        "UserPromptSubmit": "Starting", "PreToolUse": "Running tools",
        "PostToolUse": "Working", "PostToolUseFailure": "Recovering",
        "PermissionRequest": "Waiting for approval", "Stop": "Turn ended",
        "SessionEnd": "Session ended",
    },
    "gemini-cli": {
        "BeforeAgent": "Starting", "BeforeTool": "Running tools",
        "AfterTool": "Working", "AfterAgent": "Turn ended", "SessionEnd": "Session ended",
    },
    "opencode": {"busy": "Working", "retry": "Recovering", "idle": "Turn ended"},
}


def observe(host, data, *, status_line=False):
    session = data.get("session_id")
    workspace = data.get("workspace", {})
    cwd = data.get("cwd") or (workspace.get("current_dir") if isinstance(workspace, dict) else None)
    if not isinstance(session, str) or not 0 < len(session) <= 128 or not isinstance(cwd, str):
        return None
    if not cwd or not Path(cwd).is_absolute():
        return None
    root = Path(cwd).resolve()
    if not profile(root, host)[1]:
        return None
    task = str(uuid5(NAMESPACE_URL, f"autorouter:{host}:{root}:{session}"))
    file = state_root().parent / "pulse/live" / (task + ".json")
    if status_line:
        if not file.is_file():
            return None
        result = json.loads(file.read_text())
        model = data.get("model")
        if isinstance(model, dict) and isinstance(model.get("display_name"), str):
            result["model"] = model["display_name"][:80]
        return format_snapshot(result, 78)
    status = EVENTS[host].get(data.get("hook_event_name"))
    if not status:
        return None
    snapshot = {
        "task": task, "thread": task, "host": host, "status": status,
        "stage": status, "updated_at": time.time(), "percentage": None,
        "scope_changed": False, "milestones": [], "eta": None, "eta_state": "unavailable",
    }
    atomic(file, json.dumps(snapshot).encode())
    return None


def main(argv):
    parser = argparse.ArgumentParser(prog="autorouter pulse-hook")
    parser.add_argument("--host", choices=EVENTS, required=True)
    parser.add_argument("--status-line", action="store_true")
    args = parser.parse_args(argv)
    try:
        if os.environ.get("AUTOROUTER_PULSE_OFF"):
            return
        data = json.loads(sys.stdin.buffer.read(1_048_576 + 1))
        if not isinstance(data, dict):
            return
        text = observe(args.host, data, status_line=args.status_line)
        if text:
            print(text)
    except (OSError, TypeError, ValueError):
        # Observers cannot fail or block normal host execution.
        pass
    finally:
        if args.host == "gemini-cli" and not args.status_line:
            print("{}")
