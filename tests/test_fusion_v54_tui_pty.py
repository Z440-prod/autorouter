"""V5.4 TUI: workspace, budget and Claude assignment screens in a real PTY (offline fixture, no inference)."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
sys.path.insert(0, str(ROOT / "scripts"))
from autorouter.fusion_tui import binary  # noqa: E402

try:
    import pyte  # noqa: F401  (optional: rendering the screen needs a terminal emulator)
except ImportError:
    pyte = None


@unittest.skipUnless(pyte and binary(), "needs the built TUI and pyte")
class WorkspaceScreens(unittest.TestCase):
    def test_workspace_budget_and_claude_assignment(self):
        import importlib.util
        import tempfile
        spec = importlib.util.spec_from_file_location("capture", ROOT / "scripts/tui-capture.py")
        capture = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(capture)
        with tempfile.TemporaryDirectory(prefix="fusion-demo-") as temp:
            work = Path(temp)
            subprocess.run([sys.executable, str(ROOT / "scripts/acceptance-agentic.py"), "setup", temp, "--multi"],
                           check=True, capture_output=True)
            fixture = work / "fixture.json"
            fixture.write_text(json.dumps({
                "investigate": {"calls": [], "reply": {"summary": "Three open items", "plan": ["fix"],
                                                       "needs_changes": True, "blockers": []}},
                "implement": {"calls": [], "reply": {"summary": "Implemented", "findings": [], "blockers": [],
                                                     "next_action": ""}}}))
            env = {"HOME": temp, "PATH": os.environ["PATH"], "PYTHONPATH": str(ROOT / "src"),
                   "TERM": "xterm-256color", "AUTOROUTER_HOME": temp + "/state",
                   "AUTOROUTER_BACKEND": f"{ROOT}/runtime/target/release/autorouter-runtime fusion-service"}
            term = capture.Term([binary()], 120, 44, env=env, cwd=str(work / "app"))
            self.addCleanup(lambda: os.kill(term.pid, 9))
            term.pump(2.5)
            shots = {}

            def show(name, command, wait=2.5):
                term.send(command, 0.4)
                term.send(b"\r", wait)
                shots[name] = "\n".join(line.rstrip() for line in term.screen.display)

            show("repo", f"/repo bench {work / 'bench'}")
            show("check", "/check main python3 -m unittest discover -s tests")
            show("workspace", "/workspace")
            show("budget", "/budget turbo", 0.8)
            show("agentic", "/agentic claude security-review", 0.8)
            show("fixture", f"/fixture {fixture}", 0.8)
            show("assignment", "Continue development", 8)
            if os.environ.get("AUTOROUTER_CAPTURE"):
                out = Path(os.environ["AUTOROUTER_CAPTURE"])
                out.mkdir(parents=True, exist_ok=True)
                for name, text in shots.items():
                    (out / f"120x44-{name}.txt").write_text(text.replace(temp, "/tmp/fusion-demo") + "\n")
            self.assertIn("bench", shots["workspace"])
            self.assertIn("uncommitted", shots["workspace"])
            self.assertIn("budget profile turbo", shots["budget"])
            self.assertIn("security-review", shots["agentic"])
            final = shots["assignment"]
            self.assertIn("/fusion-task", final)
            self.assertIn("200.0k", final)


if __name__ == "__main__":
    unittest.main()
