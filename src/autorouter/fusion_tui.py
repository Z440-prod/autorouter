"""Locate and launch the Rust terminal frontend; the Python process only supervises it."""
import os
from pathlib import Path
import subprocess
import sys


def binary():
    candidates = []
    if os.environ.get("AUTOROUTER_TUI"):
        candidates.append(Path(os.environ["AUTOROUTER_TUI"]))
    release = os.environ.get("AUTOROUTER_RELEASE")
    if release:
        candidates.append(Path(release) / "bin/autorouter-tui")
    here = Path(__file__).resolve()
    candidates += [here.parents[2] / "bin/autorouter-tui", here.parents[2] / "tui/target/release/autorouter-tui"]
    return next((str(c) for c in candidates if c.is_file() and os.access(c, os.X_OK)), None)


def launch():
    """Run the TUI; return its exit code, or None when it is not installed."""
    exe = binary()
    if not exe:
        return None
    env = dict(os.environ)
    env.setdefault("AUTOROUTER_BACKEND", f"{sys.executable} -m autorouter.fusion_service")
    src = str(Path(__file__).resolve().parents[1])
    env["PYTHONPATH"] = src + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
    try:
        return subprocess.run([exe, *sys.argv[1:]], env=env).returncode
    except KeyboardInterrupt:
        return 130
