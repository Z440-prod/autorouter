"""Administration commands answer the same natively and in Python."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fixture_guard import guarded  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "runtime/target/release/autorouter-runtime"


@unittest.skipUnless(BINARY.is_file(), "needs the release build")
class NativeAdmin(unittest.TestCase):
    maxDiff = None

    def session(self, program, commands):
        base = Path(self.enterContext(guarded(".velocity-admin-")))
        repo, other = base / "repo", base / "other"
        for path in (repo, other):
            path.mkdir()
            env = {"PATH": os.environ["PATH"], "HOME": str(base), "GIT_CONFIG_GLOBAL": os.devnull,
                   "GIT_AUTHOR_DATE": "2026-01-01T00:00:00+00:00",
                   "GIT_COMMITTER_DATE": "2026-01-01T00:00:00+00:00"}
            (path / "a.py").write_text("VALUE = 1\n")
            for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "base"]):
                subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@invalid", *args], cwd=path,
                               env=env, check=True)
        env = {"PATH": os.environ["PATH"], "HOME": str(base), "LANG": "C.UTF-8", "AUTOROUTER_CONTEXT": "0",
               "AUTOROUTER_HOME": str(base / "state"), "XDG_STATE_HOME": str(base / "xdg"),
               "AUTOROUTER_RELEASE": str(ROOT), "PYTHONPATH": str(ROOT / "src")}
        out = []
        for command in commands:
            args = [a.replace("<other>", str(other)) for a in command]
            done = subprocess.run([*program, *args], cwd=repo, env=env, capture_output=True, text=True,
                                  stdin=subprocess.DEVNULL, timeout=60)
            text = done.stdout.replace(str(base), "<base>")
            out.append((command, done.returncode == 0, json.loads(text) if done.returncode == 0 else
                        done.stderr.split(": ", 1)[-1].strip().replace("Invalid: ", "")))
        return out

    def test_workspace_publication_control_and_connections(self):
        commands = [["fusion-workspace", "show"], ["fusion-workspace", "add-repo", "lib", "<other>"],
                    ["fusion-workspace", "verify", "main", "python3", "-m", "unittest"],
                    ["fusion-workspace", "dirty", "snapshot"], ["fusion-workspace", "show"],
                    ["fusion-workspace", "add-repo", "lib"], ["fusion-workspace", "remove-repo", "lib"],
                    ["publication", "0" * 24], ["control", "0" * 24, "implement", "cancel"],
                    ["disconnect", "local"], ["disconnect"]]
        python = self.session([sys.executable, "-m", "autorouter.fusion_cli"], commands)
        native = self.session([str(BINARY)], commands)
        for expected, actual in zip(python, native):
            if expected[1]:
                self.assertEqual(expected, actual)
            else:  # wording of refusals may differ; refusing may not
                self.assertFalse(actual[1], actual)


if __name__ == "__main__":
    unittest.main()
