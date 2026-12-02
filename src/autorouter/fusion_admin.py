"""`autorouter claude ...` and `autorouter local ...` administrative commands."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

from . import local_service

SKILLS = ("fusion-task", "fusion-review", "fusion-status", "fusion-submit")
SERVER = "fusion"


def assets():
    return Path(__file__).parent / "assets" / "claude-skills"


def launcher():
    return str(Path.home() / ".local/bin/autorouter")


def claude_install(force=False):
    binary = shutil.which("claude")
    if not binary:
        raise SystemExit("Claude Code is not installed (code.claude.com); nothing changed.")
    target = Path.home() / ".claude/skills"
    done = []
    for name in SKILLS:
        src, dst = assets() / name / "SKILL.md", target / name / "SKILL.md"
        if dst.exists() and dst.read_bytes() != src.read_bytes() and not force:
            done.append(f"{name}: differs from the installed copy, left alone (use --force)")
            continue
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(src.read_bytes())
        done.append(f"{name}: installed")
    have = subprocess.run([binary, "mcp", "get", SERVER], capture_output=True, text=True, timeout=60)
    if have.returncode == 0 and not force:
        done.append("mcp server: already registered")
    else:
        if have.returncode == 0:
            subprocess.run([binary, "mcp", "remove", "--scope", "user", SERVER], capture_output=True, timeout=60)
        add = subprocess.run([binary, "mcp", "add", "--scope", "user", SERVER, "--", launcher(), "fusion-mcp"],
                             capture_output=True, text=True, timeout=60)
        done.append("mcp server: registered (user scope, stdio, no network)" if add.returncode == 0
                    else "mcp server: FAILED " + (add.stderr or add.stdout).strip()[:200])
    return done


def claude_status():
    binary = shutil.which("claude")
    skills = {n: (Path.home() / ".claude/skills" / n / "SKILL.md").is_file() for n in SKILLS}
    out = {"claude_installed": bool(binary), "skills": skills}
    if binary:
        got = subprocess.run([binary, "mcp", "get", SERVER], capture_output=True, text=True, timeout=60)
        out["mcp"] = (got.stdout or got.stderr).strip()[:400]
    return out


def claude_uninstall():
    binary = shutil.which("claude")
    for name in SKILLS:
        shutil.rmtree(Path.home() / ".claude/skills" / name, ignore_errors=True)
    if binary:
        subprocess.run([binary, "mcp", "remove", "--scope", "user", SERVER], capture_output=True, timeout=60)
    return ["removed fusion skills and MCP registration"]


def codex_mcp_command():
    return f"codex mcp add {SERVER} -- {launcher()} fusion-mcp   # optional: user-run Codex sessions only"


def main(argv):
    area, sub = (argv + ["", ""])[:2]
    force = "--force" in argv
    if area == "claude":
        if sub == "install":
            print("\n".join(claude_install(force)))
            print("\nIn your own Claude Code session use /fusion-task, /fusion-review, /fusion-status, /fusion-submit.")
            print("Fusion never uses your Claude subscription credentials; nothing runs until you invoke a skill.")
        elif sub == "status":
            print(json.dumps(claude_status(), indent=2))
        elif sub == "uninstall":
            print("\n".join(claude_uninstall()))
        else:
            raise SystemExit("usage: autorouter claude install|status|uninstall [--force]")
    elif area == "local":
        if sub in {"", "status"}:
            print(json.dumps(local_service.status(), indent=2))
        elif sub == "start":
            print(json.dumps(local_service.start(), indent=2))
        elif sub == "stop":
            print(json.dumps(local_service.stop(), indent=2))
        elif sub == "capabilities":
            print(json.dumps(local_service.capabilities(), indent=2))
        elif sub == "bench":
            print(json.dumps(local_service.benchmark(), indent=2))
        elif sub == "configure":
            pairs = dict(a.split("=", 1) for a in argv[2:] if "=" in a)
            print(json.dumps(local_service.configure(**{k: int(v) for k, v in pairs.items()}), indent=2))
        else:
            raise SystemExit("usage: autorouter local status|start|stop|capabilities|bench|configure threads=N context=N idle_seconds=N gpu_layers=N")
    return 0
