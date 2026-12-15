#!/usr/bin/env python3
"""Live PTY harness. Saves real terminal output; never supplies mocked responses."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import time
import uuid
import pexpect

from fixture_guard import guarded
from native_pty import check_hooks, terminal


def production_smoke(executable, log):
    """Two small signed-in turns on the installed launcher and already-running daemon."""
    executable = str(Path(executable).absolute())
    socket = Path(os.environ["XDG_RUNTIME_DIR"]) / "autorouter-velocity/app-server.sock"
    assert socket.is_socket(), "Start the production App Server before running this gate"
    server_inode = socket.stat().st_ino
    log = Path(log).absolute()
    with guarded(".velocity-production-pty-") as work:
        root = Path(work)
        cwd = root / "repo"
        cwd.mkdir()
        subprocess.run(["git", "init", "-q", cwd], check=True)
        env = {**os.environ, "PATH": "/usr/bin:/bin", "XDG_STATE_HOME": str(root / "state"),
               "AUTOROUTER_HOME": str(root / "router")}
        for override in ("AUTOROUTER_VELOCITY_CODEX", "AUTOROUTER_ENABLED"):
            env.pop(override, None)
        proof = f"PTY-{uuid.uuid4().hex[:12]}"
        (cwd / "sample.txt").write_text(f"{proof}\n")
        flags = ["--no-alt-screen"]
        with terminal(executable, ["native", *flags], cwd, env, log) as tty:
            tty.wait("state=idle:app=codex")
            tty.submit("Use a shell command to read sample.txt here. Reply only with its contents.")
            tty.wait("state=working:app=codex")
            tty.wait(proof, timeout=90)
            tty.wait("state=done:app=codex", timeout=60)
            tty.submit("In this disposable workspace, use apply_patch to add check.c with only "
                       "int main(void) { return 0; }. Run this exact command: "
                       "TMPDIR=\"$PWD\" cc -o check check.c && ./check && printf passed > compiled.txt. "
                       "Reply with the result in one line.")
            tty.wait("state=working:app=codex")
            tty.wait("state=done:app=codex", timeout=90)
            assert (cwd / "compiled.txt").read_text() == "passed", "Compilation did not complete"
            tty.exit()
        with terminal(executable, ["resume", "--last", *flags], cwd, env,
                      log.with_suffix(".resume.log")) as tty:
            tty.wait("compiled.txt")
            tty.wait(r"state=(idle|done):app=codex| · Ready", seen=True)
            tty.exit()
    assert server_inode == socket.stat().st_ino, "The App Server changed during the smoke test"
    print(json.dumps({"scope": "installed launcher, existing App Server and production sandbox",
                      "restricted_path": True, "live_turns": 2, "inspection_compile_resume": "pass",
                      "log": str(log)}))


p = argparse.ArgumentParser()
p.add_argument('executable')
p.add_argument('--prompt', action='append', default=[])
p.add_argument('--production', action='store_true',
               help='Run two small signed-in turns on the actual installed launcher and daemon')
p.add_argument('--resume', action='store_true')
p.add_argument('--sandbox')
p.add_argument('--deny-approval', action='store_true')
p.add_argument('--bare', action='store_true')
p.add_argument('--autorouter', action='store_true', help='Activate routing on a staged native binary')
p.add_argument('--model')
p.add_argument('--config', action='append', default=[])
p.add_argument('--columns', type=int, default=130)
p.add_argument('--effort')
p.add_argument('--cancel-after', type=float)
p.add_argument('--cwd', default=str(Path(__file__).resolve().parents[1] / 'examples/ledger'))
p.add_argument('--log', required=True)
a = p.parse_args()
if a.production:
    production_smoke(a.executable, a.log)
    raise SystemExit(0)
runtime = Path(a.log).resolve().with_suffix('.runtime')
args = ['--no-alt-screen', '-C', a.cwd, '-c', 'log_dir=' + json.dumps(str(runtime))]
if a.bare:
    args = []
for value in a.config:
    args += ['-c', value]
if a.sandbox:
    args += ['-s', a.sandbox, '-a', 'on-request']
if a.model:
    args += ['-m', a.model]
if a.effort:
    args += ['-c', 'model_reasoning_effort=' + a.effort]
if a.resume:
    args += ['resume', '--last']
env = dict(os.environ, TERM='xterm-256color', RUST_LOG='autorouter=info')
if a.autorouter:
    args = ['--no-daemon', '--enable', 'step_model_switching', *args]
    env['AUTOROUTER_ENABLED'] = '1'
    if a.model:
        env['AUTOROUTER_PIN_MODEL'] = '1'
    if a.effort:
        env['AUTOROUTER_PIN_EFFORT'] = '1'
with open(a.log, 'w') as log:
    child = pexpect.spawn(a.executable, args, cwd=a.cwd, env=env, encoding='utf-8', timeout=120, dimensions=(38, 120))
    child.logfile_read = log

    def wait_for(pattern, timeout=120):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            match = child.expect([pattern, '\x1b\\[6n', 'Do you trust|Trust this folder', 'Press enter to continue', 'github.com/openai/codex/releases/latest', pexpect.EOF], timeout=max(1, deadline-time.monotonic()))
            if match == 0:
                return
            if match == 1:
                child.send('\x1b[1;1R')
            elif match in (2, 3):
                child.send('\r')
            elif match == 4:
                child.send('\x1b')
            else:
                raise RuntimeError('Codex exited unexpectedly')
        raise TimeoutError(pattern)

    wait_for('state=idle:app=codex')
    time.sleep(3)
    child.setwinsize(42, a.columns)
    for prompt in a.prompt:
        child.send('\x1b[200~' + prompt + '\x1b[201~')
        time.sleep(0.5)
        child.send('\r')
        wait_for('state=working:app=codex', timeout=30)
        if a.deny_approval:
            wait_for('Would you like|Do you want to|approve this|Approve|Allow once', timeout=120)
            child.send('\x1b')
            wait_for('state=done:app=codex|state=idle:app=codex', timeout=120)
        elif a.cancel_after is not None:
            time.sleep(a.cancel_after)
            child.sendcontrol('c')
            wait_for('state=idle:app=codex|state=done:app=codex|Interrupted', timeout=30)
        else:
            wait_for('state=done:app=codex', timeout=300)
        time.sleep(1)
    if not a.bare:
        child.send('\x1b')  # Dismiss a rate-limit notice before exercising the editor.
        time.sleep(0.3)
        child.send('/status')
        time.sleep(0.5)
        child.send('\r')
        time.sleep(1)
        child.send('/diff')
        time.sleep(0.5)
        child.send('\r')
        time.sleep(1)
        child.send('q')
        time.sleep(0.3)
        child.send('\x1b')
        child.sendcontrol('u')
    child.sendcontrol('c')
    time.sleep(0.5)
    child.sendcontrol('c')
    try:
        child.expect(pexpect.EOF, timeout=15)
    except pexpect.TIMEOUT:
        child.send('\x1b')
        child.sendcontrol('u')
        child.sendcontrol('d')
        child.expect(pexpect.EOF, timeout=15)
    child.close()
    print({'exitstatus': child.exitstatus, 'signalstatus': child.signalstatus, 'log': a.log})
    assert child.exitstatus == 0, 'Expected native Codex to exit normally'
text = Path(a.log).read_text()
check_hooks(text)
assert 'AutoRouter >' not in text
assert len(text) > 500, 'Expected a real terminal UI transcript'
