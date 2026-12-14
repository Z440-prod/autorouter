#!/usr/bin/env python3
"""Run the built job scheduler with the pinned engine against a scripted provider."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_guard import guarded  # noqa: E402

HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    base = load("test-velocity-runtime")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("codex", type=Path)
    parser.add_argument("runtime", type=Path)
    options = parser.parse_args()
    engine, runtime = options.codex.resolve(), options.runtime.resolve()

    with guarded(".velocity-jobs-") as work, \
            base.local_provider() as provider:
        root = Path(work)
        cwd, env = base.fixture(root, provider, engine)
        shim = root / "engine"
        shim.mkdir()
        shutil.copy2(HERE / "test-velocity-routing.py", shim / "codex")
        (shim / "codex-code-mode-host").symlink_to(engine.with_name("codex-code-mode-host"))
        env.update(AUTOROUTER_VELOCITY_CODEX=str(shim / "codex"), FIXTURE_ENGINE=str(engine),
                   FIXTURE_LOG=str(root / "log"), PYTHONPATH=os.pathsep.join(p for p in sys.path if p))
        del env["XDG_RUNTIME_DIR"]
        store = root / "state/autorouter/velocity/jobs"

        def run(*args, **extra):
            done = subprocess.run([runtime, "job", *args], cwd=cwd, env={**env, **extra},
                                  stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
            assert done.returncode == 0, (args, done.stderr[-1500:])
            return done.stdout

        def job(ident):
            return json.loads(run("show", ident))

        def add(task, *flags):
            return run("add", *flags, "--", task).strip()

        def edit(ident, **changes):
            path = store / f"{ident}.json"
            path.write_text(json.dumps({**json.loads(path.read_text()), **changes}))

        def script(*responses):
            provider.requests.clear()
            provider.responses.clear()
            provider.responses.extend(responses)

        def worker():
            return subprocess.Popen([runtime, "job", "work"], cwd=cwd, env=env,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL, start_new_session=True)

        def wait_for(predicate, what):
            deadline = time.monotonic() + 40
            while not predicate():
                assert time.monotonic() < deadline, what
                time.sleep(.05)

        done = [base.assistant("done")]
        report = {}

        script()
        automatic = add("Write the alpha report", "--auto-resume")
        manual = add("Write the beta report")
        run("work", FIXTURE_USED="100")
        assert [job(j)["status"] for j in (automatic, manual)] == ["provider_exhausted"] * 2
        assert job(automatic)["resume_after"] > time.time() + 3000
        run("work", FIXTURE_USED="100")
        assert not provider.requests and job(automatic)["attempts"] == 0
        report["exhausted_window_makes_no_request"] = "pass"

        for ident in (automatic, manual):
            edit(ident, resume_after=int(time.time()) - 1)
        script(done)
        run("work")
        assert job(automatic)["status"] == "completed", job(automatic)
        assert job(automatic)["usage"]["output_tokens"] == 5 and job(automatic)["thread"]
        assert job(manual)["status"] == "paused" and len(provider.requests) == 1
        report["resumes_only_what_was_authorized"] = "pass"

        script(done)
        edit(automatic, status="queued")
        run("work")
        carried = json.dumps(provider.requests[0]["input"])
        assert "Write the alpha report" in carried and "Continue the earlier task" in carried
        report["resume_keeps_the_conversation"] = "pass"

        script(done)
        run("resume", manual)
        first, second = worker(), worker()
        first.wait(timeout=90)
        second.wait(timeout=90)
        assert len(provider.requests) == 1 and job(manual)["attempts"] == 1
        report["concurrent_workers_run_once"] = "pass"

        def sleeper(marker):
            return [base.out_item({"type": "custom_tool_call", "name": "exec", "call_id": marker,
                                   "input": f'text(JSON.stringify(await tools.exec_command('
                                            f'{{cmd: "exec -a {marker} sleep 45", yield_time_ms: 30000}})));'})]

        def running(marker):
            return subprocess.run(["pgrep", "-f", f"^{marker} 45"], capture_output=True).returncode == 0

        marker = f"velocity-job-cancel-{os.getpid()}"
        script(sleeper(marker))
        ident = add("Run the long check")
        process = worker()
        wait_for(lambda: running(marker), "job command never started")
        run("cancel", ident)
        process.wait(timeout=30)
        assert job(ident)["status"] == "cancelled", job(ident)
        wait_for(lambda: not running(marker), "cancelled command survived")
        report["cancel_stops_the_process_tree"] = "pass"

        marker = f"velocity-job-crash-{os.getpid()}"
        script(sleeper(marker))
        ident = add("Run the other long check", "--auto-resume")
        process = worker()
        wait_for(lambda: running(marker), "job command never started")
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        sent = len(provider.requests)
        run("work")
        assert job(ident)["status"] == "paused" and "interrupted" in job(ident)["note"], job(ident)
        assert len(provider.requests) == sent
        report["interrupted_job_is_not_replayed"] = "pass"
        # A worker killed outright cannot clean up; systemd's control group does that in service.
        subprocess.run(["pkill", "-f", f"^{marker} 45"])

        refused = subprocess.run([runtime, "job", "add", "--dir", str(Path.home()), "--", "x"],
                                 env=env, capture_output=True, text=True, timeout=30)
        assert refused.returncode
        report["home_directory_refused"] = "pass"
        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
