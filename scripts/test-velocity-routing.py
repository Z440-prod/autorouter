#!/usr/bin/env python3
"""Drive the built AutoRouter binary and the pinned engine against a scripted provider.

The binary under test runs unmodified. This file also serves as its "engine": it
forwards to the real Codex package and answers only the account, catalog and
config reads, so no ChatGPT allowance is used.
"""
import argparse
import asyncio
import importlib.util
import hashlib
import json
import os
import shlex
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_guard import guarded  # noqa: E402

MODELS = ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"]
EFFORTS = ["low", "medium", "high", "xhigh", "max", "ultra"]


def answer(method):
    if method == "account/read":
        return {"account": {"type": "chatgpt", "email": "fixture@invalid", "planType": "plus"},
                "requiresOpenaiAuth": True}
    if method == "account/rateLimits/read":
        used = float(os.environ.get("FIXTURE_USED", "10"))
        return {"ordinaryUsageAllowed": used < 100, "rateLimits": {
            "credits": {"hasCredits": "FIXTURE_CREDITS" in os.environ, "unlimited": False},
            "primary": {"usedPercent": used, "resetsAt": int(time.time()) + 4000}}}
    if method == "model/list":
        efforts = [{"reasoningEffort": e, "description": e} for e in EFFORTS]
        return {"data": [{"id": m, "model": m, "displayName": m, "description": m,
                          "hidden": False, "isDefault": m == MODELS[0], "inputModalities": ["text"],
                          "defaultReasoningEffort": "medium", "supportedReasoningEfforts": efforts}
                         for m in MODELS], "nextCursor": None}
    if method == "config/read":
        return {"config": {}}
    return None


def redirect(args):
    """The sandbox re-execs the engine, so the real binary needs the read grant, not this shim."""
    shim = json.dumps(os.path.abspath(sys.argv[0]))
    forwarded = [a.replace(shim, json.dumps(os.environ["FIXTURE_ENGINE"])) for a in args]
    assert not any('/engine/codex"="read"' in a for a in forwarded), "shim kept the sandbox grant"
    return forwarded


def rewrite(args):
    real = os.environ["FIXTURE_ENGINE"]
    drop = ('model_provider=', 'chatgpt_base_url=', 'forced_login_method=')
    forwarded = []
    for arg in redirect(args):
        if arg.startswith(drop):
            forwarded.pop()  # the preceding -c
            continue
        forwarded.append(arg)
    return [real, "-c", 'model_provider="fixture"', *forwarded]


def record(message):
    with open(os.environ["FIXTURE_LOG"], "a") as log:
        log.write(json.dumps(message) + "\n")


async def listen(args):
    """The same substitutions for an engine that serves a socket, as the relay runs it."""
    import websockets
    index = args.index("--listen") + 1
    public = args[index].removeprefix("unix://")
    private = public + ".real"
    command = rewrite([*args[:index], f"unix://{private}", *args[index + 1:]])
    engine = subprocess.Popen(command)

    async def handle(client):
        async with websockets.unix_connect(path=private, uri="ws://localhost/rpc",
                                           max_size=None) as upstream:
            async def inbound():
                async for raw in client:
                    message = json.loads(raw)
                    record(message)
                    result = answer(message.get("method"))
                    if result is None:
                        await upstream.send(raw)
                    else:
                        await client.send(json.dumps({"id": message["id"], "result": result}))

            async def outbound():
                async for raw in upstream:
                    await client.send(raw)

            tasks = [asyncio.ensure_future(t()) for t in (inbound, outbound)]
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in tasks:
                task.cancel()

    try:
        while not os.path.exists(private):
            assert engine.poll() is None, "engine exited"
            await asyncio.sleep(.02)
        stop = asyncio.get_running_loop().create_future()
        import signal
        asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, stop.set_result, None)
        async with websockets.unix_serve(handle, path=public, max_size=None):
            os.chmod(public, 0o600)
            await stop
    finally:
        engine.terminate()
        engine.wait(timeout=5)


def server(args):
    engine = subprocess.Popen(rewrite(args),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    lock = threading.Lock()

    def emit(line):
        with lock:
            sys.stdout.write(line)
            sys.stdout.flush()

    def pump():
        for line in engine.stdout:
            emit(line)

    reader = threading.Thread(target=pump)
    reader.start()
    for line in sys.stdin:
        message = json.loads(line)
        record(message)
        result = answer(message.get("method"))
        if result is None:
            engine.stdin.write(line)
            engine.stdin.flush()
        else:
            emit(json.dumps({"id": message["id"], "result": result}) + "\n")
    engine.stdin.close()
    engine.wait(timeout=10)
    reader.join()


async def terminal(socket, prompts):
    """A scripted stand-in for the native terminal on the far side of the relay."""
    import websockets
    events = []
    async with websockets.unix_connect(path=socket, uri="ws://localhost/rpc", max_size=None) as ws:
        ident = 0

        async def call(method, params):
            nonlocal ident
            ident += 1
            await ws.send(json.dumps({"id": ident, "method": method, "params": params}))
            while True:
                message = json.loads(await ws.recv())
                if message.get("id") == ident and "method" not in message:
                    assert "error" not in message, (method, message)
                    return message["result"]
                events.append(message)

        await call("initialize", {"clientInfo": {"name": "fixture", "version": "1"},
                                  "capabilities": {"experimentalApi": True}})
        await ws.send('{"method":"initialized"}')
        # What the real terminal sends over --remote: no folder, and the generic sandbox.
        earlier = os.environ.get("FIXTURE_RESUME")
        started = await call(*(("thread/resume", {"threadId": earlier}) if earlier else
                               ("thread/start", {"cwd": None, "sandbox": "workspace-write"})))
        events.append({"method": "fixture/thread", "params": started})
        thread = started["thread"]["id"]
        for prompt in prompts:
            if prompt.startswith("/write "):
                _, path, content = prompt.split(" ", 2)
                Path(path).write_text(content + "\n")
                continue
            if prompt == "/compact":
                await call("thread/compact/start", {"threadId": thread})
                while json.loads(await ws.recv()).get("method") != "turn/completed":
                    pass
                continue
            try:
                turn = await call("turn/start", {"threadId": thread,
                                                 "input": [{"type": "text", "text": prompt}]})
            except AssertionError as refused:
                events.append({"method": "fixture/refused", "params": str(refused)})
                continue
            while True:
                message = json.loads(await ws.recv())
                events.append(message)
                if "id" in message and "method" in message:
                    # An approval request: a scripted terminal never grants one.
                    await ws.send(json.dumps({"id": message["id"], "result": {"decision": "decline"}}))
                if (message.get("method") == "turn/completed"
                        and message["params"]["turn"]["id"] == turn["turn"]["id"]):
                    break
    Path(os.environ["FIXTURE_EVENTS"]).write_text(json.dumps(events))


def engine_role(args):
    if os.environ.get("FIXTURE_LIVE") and "--remote" not in args:
        # Real provider: change only the sandbox read grant, which must name the real binary.
        real = os.environ["FIXTURE_ENGINE"]
        os.execv(real, [real, *redirect(args)])
    if "--remote" in args and os.environ.get("FIXTURE_TUI"):
        os.execv(os.environ["FIXTURE_ENGINE"], rewrite(args))
    elif "--remote" in args:
        socket = args[args.index("--remote") + 1].removeprefix("unix://")
        limit = 560 if os.environ.get("FIXTURE_LIVE") else 60
        asyncio.run(asyncio.wait_for(terminal(socket, json.loads(os.environ["FIXTURE_PROMPTS"])), limit))
    elif "--listen" in args:
        asyncio.run(listen(args))
    elif "exec" in args:
        os.execv(os.environ["FIXTURE_ENGINE"], rewrite(args))
    elif "app-server" in args:
        server(args)
    else:
        sys.exit(1)  # "debug models": optional catalog details are unavailable.


def native_terminal(runtime, cwd, env, provider, base, note, shell):
    """Use a real terminal and the production sandbox with only the provider simulated."""
    import websockets

    from native_pty import terminal

    config = Path(env["CODEX_HOME"])
    with (config / "config.toml").open("a") as handle:
        handle.write(f'\n[projects.{json.dumps(str(cwd))}]\ntrust_level = "trusted"\n')
    hook = config / "acceptance-hook.py"
    marker = cwd / "hook-prompts.jsonl"
    hook.write_text(
        'import json, sys\n'
        'from pathlib import Path\n'
        'payload = json.load(sys.stdin)\n'
        f'with Path({str(marker)!r}).open("a") as handle:\n'
        '    handle.write(json.dumps(payload["prompt"]) + "\\n")\n'
    )
    home = cwd.parent / "hook-home"
    launcher = home / ".local/bin/velocity-acceptance-hook"
    launcher.parent.mkdir(parents=True)
    launcher.write_text(f"#!/bin/sh\nexec /usr/bin/python3 {shlex.quote(str(hook))}\n")
    launcher.chmod(0o700)
    (config / "hooks.json").write_text(json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": [{
        "type": "command", "command": launcher.name
    }]}]}}))
    socket = cwd.parent / "pty-run" / "autorouter-velocity/app-server.sock"
    socket.parent.parent.mkdir(mode=0o700)
    socket.parent.mkdir(mode=0o700)
    env = {**env, "HOME": str(home), "PATH": "/usr/bin:/bin", "XDG_RUNTIME_DIR": str(socket.parent.parent),
           "FIXTURE_TUI": "1"}
    service = subprocess.Popen([runtime, "runtime-server"], cwd=cwd.parent, env=env,
                               stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)

    async def trust_hook():
        async with websockets.unix_connect(path=socket, uri="ws://localhost/rpc") as ws:
            client = base.Client(ws)
            await client.init()
            listed = await client.call("hooks/list", {"cwds": [str(cwd)]})
            hooks = listed["data"][0]["hooks"]
            assert len(hooks) == 1, hooks
            await client.call("config/batchWrite", {"edits": [{
                "keyPath": "hooks.state", "value": {hooks[0]["key"]: {
                    "trusted_hash": hooks[0]["currentHash"]}}, "mergeStrategy": "upsert"
            }], "reloadUserConfig": True})

    def until(check, label):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if value := check():
                return value
            if service.poll() is not None:
                raise AssertionError(f"App Server exited: {service.stderr.read()[-2000:]}")
            time.sleep(.025)
        raise AssertionError(f"Timed out waiting for {label}")

    try:
        until(socket.exists, "the already-running App Server socket")
        asyncio.run(trust_hook())
        quick, deep = "List the files here", "Design the crash recovery architecture for the retry limit"
        cancel = "Run the background worker and wait for it to finish"
        worker_name = f"velocity-pty-{service.pid}"
        fixture = cwd / "check.c"
        patch = "*** Begin Patch\n*** Add File: check.c\n+int main(void) { return 0; }\n*** End Patch"
        edit = [base.out_item({"type": "custom_tool_call", "name": "exec", "call_id": "pty-edit",
                               "input": f"text(await tools.apply_patch({json.dumps(patch)}));"})]
        hold = [base.out_item({"type": "custom_tool_call", "name": "exec", "call_id": "pty-worker",
                               "input": f'text(await tools.exec_command({{cmd: "exec -a {worker_name} '
                                        '/usr/bin/sleep 40", yield_time_ms: 10000}));'})]
        outside = cwd.parent / "outside-pty.txt"
        outside.write_text("OUTSIDE_PTY_FIXTURE\n")
        provider.requests.clear()
        provider.responses.clear()
        provider.responses.extend([
            shell("pwd && cat sample.txt"), [base.assistant("PTY_INSPECTED")],
            edit,
            shell('TMPDIR="$PWD" cc -o check check.c && ./check && printf PTY_COMPILED > compiled.txt',
                  "test ! -r ../outside-pty.txt && test ! -w /tmp && printf PTY_CONFINED"),
            [base.assistant("PTY_COMPILE_DONE")],
            hold,
        ])
        args = ["--no-alt-screen"]
        with terminal(runtime, ["native", *args], cwd, env) as tty:
            tty.wait("state=idle:app=codex")
            for prompt in (quick, deep):
                tty.submit(prompt)
                tty.wait("state=working:app=codex")
                tty.wait("state=done:app=codex")
            assert fixture.read_text() == "int main(void) { return 0; }\n"
            assert (cwd / "compiled.txt").read_text() == "PTY_COMPILED"
            inspected = json.dumps(provider.requests[1]["input"])
            assert "sample=ready" in inspected and str(cwd) in inspected, inspected[-1800:]
            generated = json.dumps(provider.requests[4]["input"])
            assert "[verified] retry.md" in generated and note in generated, "Project memory missing"
            command_result = json.loads(provider.requests[4]["input"][-1]["output"][-1]["text"])
            assert (command_result["exit_code"], command_result["output"]) == (0, "PTY_CONFINED"), command_result
            assert "OUTSIDE_PTY_FIXTURE" not in generated
            routed = [(provider.requests[i]["model"], provider.requests[i]["reasoning"]["effort"])
                      for i in (0, 2)]
            assert routed == [("gpt-6-luna", "low"), ("gpt-6.3-astra", "high")], routed

            tty.submit(cancel)
            tty.wait("state=working:app=codex")
            worker = until(lambda: base.fixture_worker(service.pid, worker_name), "background command")
            tty.process.sendcontrol("c")
            tty.wait("state=(idle|done):app=codex")
            until(lambda: not base.process_alive(worker), "cancelled worker exit")
            tty.exit()

        sessions = subprocess.check_output([runtime, "jobs"], cwd=cwd, env=env, text=True, timeout=15)
        assert len(json.loads(sessions)["loadedSessions"]) == 1 and service.poll() is None
        requests = len(provider.requests)
        with terminal(runtime, ["resume", "--last", *args], cwd, env) as resumed:
            resumed.wait("crash recovery architecture")
            resumed.wait(r"state=(idle|done):app=codex| · Ready", seen=True)
            assert len(provider.requests) == requests, "Resuming must not spend allowance"
            # A resumed session must still run the hook and reach the provider.
            provider.responses.append([base.assistant("PTY_RESUMED")])
            resumed.submit(quick)
            resumed.wait("state=working:app=codex")
            resumed.wait("state=done:app=codex")
            resumed.exit()
        assert len(provider.requests) == requests + 1
        assert [json.loads(line) for line in marker.read_text().splitlines()] == [quick, deep, cancel, quick]
        assert not provider.responses
        return {"scope": "real PTY and production sandbox, scripted provider", "models": routed,
                "hooks": 4, "project_memory": "verified", "compile_and_isolation": "pass",
                "cancel_exit_resume": "pass"}
    finally:
        service.terminate()
        try:
            service.wait(timeout=10)
        except subprocess.TimeoutExpired:
            service.kill()
            service.wait()
        socket.unlink(missing_ok=True)


def live(engine, runtime):
    """Two small authenticated turns through the relay. Uses subscription allowance."""
    with guarded(".velocity-live-") as work:
        root = Path(work)
        cwd = root / "repo"
        cwd.mkdir()
        subprocess.run(["git", "init", "-q", cwd], check=True)
        (root / "engine").mkdir()
        shutil.copy2(Path(__file__).resolve(), root / "engine" / "codex")
        (root / "engine" / "codex-code-mode-host").symlink_to(engine.with_name("codex-code-mode-host"))
        prompts = [
            "Reply with the single word ready. Run no commands.",
            "Run `python3 -m unittest absent`. Then add a file note1.txt and run that command "
            "again, then add note2.txt and run it again. Do not fix anything else. Reply with "
            "the exit codes.",
        ]
        env = dict(os.environ, AUTOROUTER_VELOCITY_CODEX=str(root / "engine" / "codex"),
                   FIXTURE_ENGINE=str(engine), FIXTURE_LIVE="1",
                   FIXTURE_EVENTS=str(root / "events"), FIXTURE_PROMPTS=json.dumps(prompts),
                   PYTHONPATH=os.pathsep.join(sys.path))
        start = time.monotonic()
        done = subprocess.run([runtime, "native"], cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                              text=True, capture_output=True, timeout=360)
        assert done.returncode == 0, done.stderr[-2000:]
        events = json.loads((root / "events").read_text())

        def of(method):
            return [e["params"] for e in events if e.get("method") == method]

        history = subprocess.check_output([runtime, "route", "history"], text=True)
        print(json.dumps({
            "wall_seconds": round(time.monotonic() - start, 2),
            "turns": [e["turn"]["status"] for e in of("turn/completed")],
            "warnings": [e["message"] for e in of("warning")],
            "rerouted": of("model/rerouted"),
            "errors": [e.get("error") for e in of("error")],
            "commands": [(e["item"]["command"], e["item"].get("exitCode"))
                         for e in of("item/completed") if e["item"]["type"] == "commandExecution"],
            "token_usage": [e["tokenUsage"]["total"] for e in of("thread/tokenUsage/updated")][-1:],
            "route_receipts": json.loads(history)[-4:],
        }, indent=2))


def accepts(runtime, preferences):
    """One tiny authenticated turn with a provider-native setting. Reports whether it was accepted."""
    with guarded(".velocity-probe-") as work:
        root = Path(work)
        state = root / "state" / "autorouter" / "velocity"
        state.mkdir(parents=True, mode=0o700)
        (state / "preferences.json").write_text(json.dumps(preferences))
        (state / "preferences.json").chmod(0o600)
        subprocess.run(["git", "init", "-q", root], check=True)
        env = dict(os.environ, XDG_STATE_HOME=str(root / "state"), XDG_RUNTIME_DIR=work)
        start = time.monotonic()
        done = subprocess.run([runtime, "exec", "--json", "--", "Reply with the single word ready."],
                              cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                              text=True, timeout=240)
        events = [json.loads(line) for line in done.stdout.splitlines() if line.startswith("{")]
        return {"preferences": preferences, "accepted": done.returncode == 0,
                "wall_seconds": round(time.monotonic() - start, 2),
                "usage": [e["usage"] for e in events if e.get("type") == "turn.completed"],
                "errors": [str(e)[:300] for e in events if "error" in e.get("type", "")
                           or e.get("item", {}).get("type") == "error"],
                "stderr": done.stderr[-300:] if done.returncode else ""}


def main():
    spec = importlib.util.spec_from_file_location(
        "acceptance", Path(__file__).with_name("test-velocity-runtime.py"))
    base = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(base)

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("codex", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("--terminal-only", action="store_true", help="run the deterministic PTY gate only")
    parser.add_argument("--live", action="store_true",
                        help="use the signed-in provider instead of the fixture")
    options = parser.parse_args()
    engine, runtime = options.codex.resolve(), options.runtime.resolve()
    if options.live:
        live(engine, runtime)
        for preferences in ({"model": "gpt-6.3-astra", "effort": "low", "speed": "priority"},
                            {"model": "gpt-6.3-astra", "effort": "persistent"}):
            print(json.dumps(accepts(runtime, preferences), indent=2))
        return

    with guarded(".velocity-routing-") as work, \
            base.local_provider() as provider:
        root = Path(work)
        cwd, env = base.fixture(root, provider, engine)
        shim = root / "engine"
        shim.mkdir()
        shutil.copy2(Path(__file__).resolve(), shim / "codex")
        (shim / "codex-code-mode-host").symlink_to(engine.with_name("codex-code-mode-host"))
        env.update(AUTOROUTER_VELOCITY_CODEX=str(shim / "codex"), FIXTURE_ENGINE=str(engine),
                   FIXTURE_LOG=str(root / "log"), FIXTURE_EVENTS=str(root / "events"),
                   PYTHONPATH=os.pathsep.join(p for p in sys.path if p))
        del env["XDG_RUNTIME_DIR"]  # no user service: the binary starts its own engine

        def run(*args, **extra):
            return subprocess.run([runtime, *args], cwd=cwd, env={**env, **extra}, stdin=subprocess.DEVNULL,
                                  text=True, capture_output=True, timeout=90)

        def session(prompts, responses):
            provider.requests.clear()
            provider.responses.clear()
            provider.responses.extend(responses)
            done = run("native", FIXTURE_PROMPTS=json.dumps(prompts))
            assert done.returncode == 0, done.stderr[-2000:]
            assert not provider.responses, (len(provider.requests), done.stderr[-2000:])
            return ([(r["model"], r["reasoning"]["effort"]) for r in provider.requests],
                    json.loads((root / "events").read_text()))

        def repair(number):
            """A code-mode program that changes a file and runs a check that still fails."""
            patch = f"*** Begin Patch\n*** Add File: attempt{number}.txt\n+{number}\n*** End Patch"
            source = (f"await tools.apply_patch({json.dumps(patch)});\n"
                      'text(JSON.stringify(await tools.exec_command({cmd: "python3 -m unittest absent"})));\n'
                      "// " + "x" * number)
            return [base.out_item({"type": "custom_tool_call", "name": "exec",
                                   "call_id": f"repair{number}", "input": source})]

        def stuck():
            return [shell("python3 -m unittest absent"), repair(1), repair(2)]

        def shell(*commands):
            source = "".join(f"text(JSON.stringify(await tools.exec_command({{cmd: {json.dumps(c)}}})));\n"
                             for c in commands)
            return [base.out_item({"type": "custom_tool_call", "name": "exec",
                                   "call_id": f"code{len(source)}", "input": source})]

        def stable_prefix():
            """A provider can only reuse its cache while earlier context is resent unchanged."""
            sent = provider.requests
            added = []
            for before, after in zip(sent, sent[1:]):
                assert after["input"][:len(before["input"])] == before["input"], "history rewritten"
                assert after.get("prompt_cache_key") == sent[0].get("prompt_cache_key")
                if after["model"] == before["model"]:
                    for part in ("instructions", "tools"):
                        assert after.get(part) == before.get(part), part
                else:
                    extra = after["input"][len(before["input"]):]
                    messages = [i for i in extra if i.get("type") == "message"]
                    added.append(sum(len(json.dumps(i)) for i in messages))
            return added

        done = [base.assistant("done")]
        report = {}

        def memory_fixture():
            vault = root / "vault"
            vault.mkdir()
            (cwd / "retry.py").write_text("LIMIT = 5\n")
            git = ["git", "-C", str(cwd), "-c", "user.name=t", "-c", "user.email=t@invalid"]
            subprocess.run([*git, "add", "retry.py"], check=True)
            subprocess.run([*git, "commit", "-qm", "retry"], check=True)
            head = subprocess.check_output(["git", "-C", str(cwd), "rev-parse", "HEAD"], text=True).strip()
            digest = hashlib.sha256((cwd / "retry.py").read_bytes()).hexdigest()
            project = subprocess.check_output(["git", "-C", str(cwd), "rev-list", "--max-parents=0",
                                               "HEAD"], text=True).split()[0]
            (vault / "retry.md").write_text(
                f"---\nautorouter_record: 1\nclass: finding\nproject: {project}\ngit_revision: {head}\n"
                f"status: verified\ndepends: {digest} retry.py\n---\n# The retry limit MARKER-7Q is 5\n")
            granted = run("workspace", "--target", "codex", "--write", "--vault", str(vault),
                          AUTOROUTER_RELEASE=str(Path(__file__).resolve().parents[1]))
            assert granted.returncode == 0, (granted.stdout, granted.stderr)

            return vault

        def project_memory(vault):
            """Notes reach interactive turns once, follow the code and survive compaction."""
            question = "Explain how the retry limit is configured and what could break"

            def copies(request, state):
                return json.dumps(request["input"]).count(f"[{state}] retry.md")

            harder = "Design the crash recovery architecture around the retry limit"
            used, events = session([question, question, "/write retry.py LIMIT = 9", question, "/compact",
                                    question, harder],
                                   [done, done, done, [base.assistant("summary")], done, done])
            sent = provider.requests
            assert copies(sent[0], "verified") == 1, "the note did not reach the first turn"
            assert copies(sent[1], "verified") == 1, "an unchanged note was repeated"
            assert copies(sent[2], "revalidation-required") == 1, "the change was not reported"
            assert copies(sent[4], "revalidation-required") == 1, "lost or doubled by compaction"
            assert sent[1]["input"][:len(sent[0]["input"])] == sent[0]["input"], "history rewritten"
            assert used[-1][0] != used[-2][0], used
            assert copies(sent[-1], "revalidation-required") == 1, "a model switch lost or doubled it"
            thread = next(e["params"]["thread"]["id"] for e in events if e["method"] == "fixture/thread")

            provider.requests.clear()
            provider.responses.extend([done])
            resumed = run("native", FIXTURE_PROMPTS=json.dumps([question]), FIXTURE_RESUME=thread)
            assert resumed.returncode == 0, resumed.stderr[-2000:]
            assert copies(provider.requests[0], "revalidation-required") == 1, "resume repeated or lost it"

            (cwd / "retry.py").write_text("LIMIT = 5\n")
            session(["List the files here"], [done])
            assert "retry.md" not in json.dumps(provider.requests[0]["input"]), "a quick turn retrieved"
            session([question], [done])
            assert "MARKER-7Q" in json.dumps(provider.requests[0]["input"])
            return "pass"

        vault = memory_fixture()
        if options.terminal_only:
            print(json.dumps(native_terminal(runtime, cwd, env, provider, base, "MARKER-7Q", shell), indent=2))
            return
        report["interactive_project_memory"] = project_memory(vault)

        shown = json.loads(run("model").stdout)
        assert (shown["mode"], shown["model"]) == ("AUTO", "auto"), shown
        report["auto_default"] = "pass"

        def offered():
            session(["List the files here"], [done])
            return "spawn_agent" in json.dumps(provider.requests[0]["input"])

        assert offered()
        assert json.loads(run("delegation", "off").stdout)["delegation"] == "off"
        assert not offered(), "sub-agent tools offered although the policy is off"
        assert json.loads(run("delegation", "auto").stdout)["delegation"] == "auto"
        assert offered()
        report["sub_agent_policy"] = "pass"


        used, _ = session(["List the files here"], [done])
        assert used == [("gpt-6-luna", "low")], used
        report["routine_avoids_astra"] = used[0]

        used, _ = session(["Design the crash recovery architecture", "go ahead",
                           "Rename that file"], [done, done, done])
        assert [m for m, _ in used] == ["gpt-6.3-astra", "gpt-6.3-astra", "gpt-6-luna"], used
        report["escalate_hold_de_escalate"] = used
        report["prefix_stable_across_turns"] = stable_prefix()

        _, events = session(["List the files here", "Show the files again"], [done, done])
        states = [e["params"]["message"] for e in events if e.get("method") == "warning"
                  and e["params"]["message"].startswith("AUTO ·")]
        assert len(states) == 1 and "gpt-6-luna low · Code Mode on" in states[0], states
        report["routing_state_notice"] = states[0]

        task = "Add a flag to the parser and keep the public API unchanged"
        used, events = session([task], [*stuck(), shell("true"), done])
        assert [m for m, _ in used[:3]] == ["gpt-6.2-sol"] * 3, used
        assert [m for m, _ in used[3:]] == ["gpt-6.3-astra"] * 2, used
        carried = json.dumps(provider.requests[-1]["input"])
        assert task in carried and "exit_code" in carried, "context lost across the switch"
        notices = [e["params"]["message"] for e in events if e.get("method") == "warning"
                   and e["params"]["message"].startswith("AUTO switched")]
        assert len(notices) == 1, notices
        assert not any(str(e.get("id", "")).startswith("autorouter-") for e in events)
        report["mid_turn_switch"] = used
        report["prefix_stable_chars_added_by_switch"] = stable_prefix()
        report["switch_notice"] = notices[0]

        # Reproducing a failure, one failed repair and every kind of probe must not escalate.
        used, events = session([task], [
            shell("python3 -m unittest absent", "make absent"),
            shell("grep -q absent sample.txt", "rg absent sample.txt", "git log -1",
                  "for f in AGENTS.md; do test -f $f; done", "cat no-such-file"),
            repair(3), done])
        assert len({m for m, _ in used}) == 1, used
        report["ordinary_iteration_does_not_escalate"] = used

        # No pause after the failures: the update races the engine's next sampling step.
        immediate = []
        for _ in range(5):
            used, _ = session([task], [*stuck(), shell("true"), done])
            immediate.append([m for m, _ in used].index("gpt-6.3-astra")
                             if any(m == "gpt-6.3-astra" for m, _ in used) else None)
        report["first_astra_request_without_pause"] = immediate

        # A model-run command must not reach the control sockets and approve itself.
        probe = ("python3 -c \"import glob,socket;p=glob.glob('/tmp/velocity-*/*.sock');"
                 "s=socket.socket(socket.AF_UNIX);s.connect(p[0]) if p else exit('HIDDEN');"
                 "print('REACHED',p)\"")
        session(["List the files here"], [shell(probe), done])
        outputs = [i for i in provider.requests[-1]["input"] if i.get("type") == "custom_tool_call_output"]
        seen = json.dumps(outputs)
        assert outputs and "REACHED [" not in seen, seen[-1500:]
        assert any(mark in seen for mark in ("HIDDEN", "PermissionError", "Permission denied",
                                             "Operation not permitted")), seen[-1500:]
        report["sandbox_cannot_reach_relay"] = "pass"

        history = json.loads(run("route", "history").stdout)
        assert any(r["completed"] is False and r["model"] == "gpt-6.2-sol" for r in history)
        report["history_receipts"] = len(history)

        provider.requests.clear()
        paused = run("native", FIXTURE_USED="100", FIXTURE_PROMPTS='["hello"]')
        assert paused.returncode == 0 and "resets in 1h" in paused.stderr, paused.stderr
        events = json.loads((root / "events").read_text())
        assert any(e.get("method") == "fixture/refused" and "resets in 1h" in e["params"]
                   for e in events), events
        assert not provider.requests
        for args, extra in ((["exec", "hello"], {"FIXTURE_USED": "100"}),
                            (["native"], {"FIXTURE_USED": "100", "FIXTURE_CREDITS": "1"}),
                            (["native"], {"FIXTURE_CREDITS": "1"})):
            refused = run(*args, FIXTURE_PROMPTS="[]", **extra)
            assert refused.returncode, (args, extra, refused.stderr)
        assert not provider.requests
        planned = run("route", "explain", "Fix the deadlock", FIXTURE_USED="100")
        assert planned.returncode == 0, planned.stderr
        report["exhaustion"] = "session opens, turn refused locally, no provider request"

        provider.requests.clear()
        provider.responses.clear()
        provider.responses.append(done)
        ran = run("exec", "Design the crash recovery architecture")
        assert ran.returncode == 0, ran.stderr[-2000:]
        assert provider.requests[0]["model"] == "gpt-6.3-astra"
        report["exec"] = "pass"

        runtime_dir = root / "run"
        service_env = {"XDG_RUNTIME_DIR": str(runtime_dir)}
        (runtime_dir / "autorouter-velocity").mkdir(mode=0o700)
        endpoint = runtime_dir / "autorouter-velocity" / "app-server.sock"
        def with_service(extra, prompts, check, home=cwd, flags=()):
            service = subprocess.Popen([runtime, "runtime-server"], cwd=home,
                                       env={**env, **service_env, **extra},
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                for _ in range(500):
                    if endpoint.exists() or service.poll() is not None:
                        break
                    time.sleep(.02)
                assert endpoint.exists(), "service did not start"
                provider.requests.clear()
                provider.responses.clear()
                provider.responses.extend([done])
                attached = run("native", *flags, FIXTURE_PROMPTS=json.dumps(prompts), **service_env)
                assert attached.returncode == 0, attached.stderr[-2000:]
                check(json.loads((root / "events").read_text()))
                loaded = json.loads(run("jobs", **service_env).stdout)["loadedSessions"]
                assert loaded and service.poll() is None, "the session did not outlive its terminal"
            finally:
                service.terminate()
                service.wait(timeout=10)
                endpoint.unlink(missing_ok=True)

        def routed(_):
            assert provider.requests[0]["model"] == "gpt-6-luna"

        def confined(events):
            """The service runs elsewhere; the session must still be this project's."""
            started = next(e["params"] for e in events if e["method"] == "fixture/thread")
            assert started["cwd"] == str(cwd), started["cwd"]
            assert "autorouter-workspace" in json.dumps(started), started

        def held(events):
            assert not provider.requests
            assert any(e.get("method") == "fixture/refused" for e in events), events

        with_service({}, ["List the files here"], routed)
        report["service_routing_and_detach"] = "pass"
        with_service({}, ["List the files here"], confined, home=root)
        with_service({}, ["Design the crash recovery architecture"], confined, home=root,
                     flags=("-m", "gpt-6-luna"))
        assert provider.requests[0]["model"] == "gpt-6-luna", "a pinned model was rerouted"
        report["service_session_uses_this_folder_and_profile"] = "pass"
        with_service({"FIXTURE_USED": "100"}, ["List the files here"], held)
        report["service_starts_when_exhausted"] = "pass"

        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "codex":
        engine_role(sys.argv[1:])
    else:
        main()
