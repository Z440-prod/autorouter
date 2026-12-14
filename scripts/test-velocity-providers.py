#!/usr/bin/env python3
"""Run Fusion through the given runtime against a fake local model and show who made the calls."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_guard import guarded  # noqa: E402

PROPOSAL = {"summary": "Nothing to change", "edits": [], "findings": [], "evidence": [], "blockers": [],
            "next_action": "None.", "help_request": {"objective": "", "files": []}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("--release", type=Path, default=Path(__file__).resolve().parent.parent,
                        help="directory holding the src/ the runtime should run")
    options = parser.parse_args()
    calls = []

    class Handler(BaseHTTPRequestHandler):
        def reply(self):
            self.rfile.read(int(self.headers.get("content-length", 0)))
            calls.append((self.path, self.headers.get("user-agent", "")))
            body = ({"data": [{"id": "fixture-model"}]} if self.path.endswith("/models") else
                    {"choices": [{"message": {"content": json.dumps(PROPOSAL)}}],
                     "usage": {"prompt_tokens": 7, "completion_tokens": 3}})
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(body).encode())

        do_GET = do_POST = reply

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    report = {}
    with guarded(".velocity-providers-") as work:
        root = Path(work)
        repo = root / "repo"
        repo.mkdir()
        for args in (["init", "-q"], ["commit", "-q", "--allow-empty", "-m", "base"]):
            subprocess.run(["git", "-C", repo, "-c", "user.name=t", "-c", "user.email=t@invalid", *args],
                           check=True)
        env = {"PATH": os.environ["PATH"], "HOME": str(root), "LANG": "C.UTF-8",
               "AUTOROUTER_HOME": str(root / "state"), "XDG_STATE_HOME": str(root / "xdg"),
               "AUTOROUTER_RELEASE": str(options.release.resolve())}

        def run(*args, **extra):
            calls.clear()
            done = subprocess.run([options.runtime.resolve(), *args], cwd=repo, env={**env, **extra},
                                  stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
            assert done.returncode in (0, 2), (args, done.stderr[-1500:])
            assert calls, (args, done.stdout[-600:], done.stderr[-600:])
            return done

        def native():
            return not any("urllib" in agent.lower() for _, agent in calls)

        run("connect", "local", "--url", url)
        assert native(), calls
        report["connect"] = "rust"
        done = run("run", "--provider", "local", "--quiet", "Summarize the repository")
        result = json.loads(done.stdout)
        assert native() and result["usage_total"]["reported_tokens"]["input"] == 7, (calls, result)
        report["run"] = {"http": "rust", "status": result["status"], "calls": len(calls)}
        done = run("run", "--provider", "local", "--quiet", "Summarize it again",
                   AUTOROUTER_NATIVE_PROVIDERS="0")
        assert not native(), calls
        report["fallback_switch"] = "python"
        codex_home = root / "codex"
        codex_home.mkdir()
        (codex_home / "scenario.json").write_text(json.dumps({
            "parent": True,
            "limits": {"ordinaryUsageAllowed": True, "rateLimits": {
                "primary": {"usedPercent": 1}, "credits": {"hasCredits": False, "unlimited": False}}},
            "turn": [{"notify": {"method": "item/completed", "params": {
                          "item": {"type": "agentMessage", "text": json.dumps(PROPOSAL)}}}},
                     {"notify": {"method": "turn/completed", "params": {
                          "turn": {"id": "turn-1", "status": "completed"}}}}]}))
        fake = options.release.resolve() / "tests/fixtures/fake_codex.py"
        fake = fake if fake.is_file() else Path(__file__).resolve().parent.parent / "tests/fixtures/fake_codex.py"
        done = subprocess.run(
            [options.runtime.resolve(), "run", "--provider", "openai", "--quiet", "Summarize it"], cwd=repo,
            env={**env, "CODEX_HOME": str(codex_home), "AUTOROUTER_OFFICIAL_CODEX": str(fake)},
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        log = [json.loads(line) for line in (codex_home / "log.jsonl").read_text().splitlines()]
        parents = {tuple(entry["parent"])[1] for entry in log if "parent" in entry}
        turns = [entry for entry in log if entry.get("method") == "turn/start"]
        assert turns and parents == {"run"}, (parents, done.stdout[-600:], done.stderr[-600:])
        report["openai_run"] = {"engine_started_by": "autorouter-runtime run", "turns": len(turns),
                                "status": json.loads(done.stdout)["status"]}
    server.shutdown()
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
