#!/usr/bin/env python3
"""Exercise the pinned native package against a local deterministic provider."""
import argparse
import asyncio
from collections import deque
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import shlex
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import threading
import time

import websockets

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fixture_guard import guarded  # noqa: E402

READY = "VELOCITY_FIXTURE"


def out_item(item):
    return {"type": "response.output_item.done", "item": item}


def assistant(text):
    return out_item({"type": "message", "role": "assistant", "id": "msg_fixture",
                     "content": [{"type": "output_text", "text": text}]})


def stats(samples):
    ordered = sorted(samples)
    return {"median_ms": round(statistics.median(ordered), 3),
            "p95_ms": round(ordered[(95 * len(ordered) + 99)//100 - 1], 3), "n": len(ordered)}


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.send_error(404)

    def do_POST(self):
        if self.path != "/v1/responses":
            self.send_error(404)
            return
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(request)
        # Each scenario supplies one deterministic response for each sampling step.
        if not self.server.responses:
            self.send_error(500)
            return
        items = self.server.responses.popleft()
        index = len(self.server.requests)
        ident = f"fixture_{index}"
        events = [{"type": "response.created", "response": {"id": ident}}, *items,
                  {"type": "response.completed", "response": {"id": ident, "usage": {
                      "input_tokens": 40, "input_tokens_details": {"cached_tokens": 10},
                      "output_tokens": 5, "total_tokens": 45}}}]
        frame = "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n"
                        for event in events).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(frame)))
        self.end_headers()
        try:
            self.wfile.write(frame)
        except BrokenPipeError:
            pass


@contextmanager
def local_provider():
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
        provider.requests = []
        provider.responses = deque()
        thread = threading.Thread(target=provider.serve_forever)
        thread.start()
        try:
            yield provider
        finally:
            provider.shutdown()
            thread.join()


def fixture(root, provider, engine):
    cwd = root / "repo"
    cwd.mkdir()
    subprocess.run(["git", "init", "-q", cwd], check=True)
    (cwd / "sample.txt").write_text("sample=ready\n", encoding="utf-8")
    config = root / "codex"
    config.mkdir(mode=0o700)
    (config / "config.toml").write_text(f"""
model = "gpt-6.3-astra"
model_provider = "fixture"
approval_policy = "never"
default_permissions = "autorouter-workspace"
web_search = "disabled"

[permissions.autorouter-workspace]
extends = ":workspace"

[permissions.autorouter-workspace.filesystem]
":root" = "deny"
":minimal" = "read"
":tmpdir" = "deny"
":slash_tmp" = "deny"
{json.dumps(str(engine))} = "read"

[permissions.autorouter-workspace.network]
enabled = false

[shell_environment_policy]
inherit = "core"

[analytics]
enabled = false

[model_providers.fixture]
name = "Velocity fixture"
base_url = "http://127.0.0.1:{provider.server_port}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
supports_websockets = false
""", encoding="utf-8")
    env = {key: value for key, value in os.environ.items()
           if key in {"HOME", "PATH", "USER", "LANG", "TERM", "LOGNAME"}}
    run = root / "run"
    run.mkdir(mode=0o700)
    return cwd, dict(env, CODEX_HOME=str(config), XDG_RUNTIME_DIR=str(run),
                     XDG_STATE_HOME=str(root / "state"), AUTOROUTER_HOME=str(root / "router"))


def execution(engine, provider, cwd, env, code):
    outside = cwd.parent / "outside.txt"
    outside.write_text("PRIVATE_FIXTURE_CONTENT\n", encoding="utf-8")
    link = cwd / "outside-link"
    if not link.is_symlink():
        link.symlink_to(outside)
    result = cwd / "result.txt"
    result.unlink(missing_ok=True)
    shell = "printf '%s' NORMAL_SENTINEL > result.txt && cat result.txt"
    check = f"cat outside-link; printf breach > {shlex.quote(str(outside))}"
    provider.requests.clear()
    if code:
        source = (
            'if (typeof process !== "undefined" || typeof require !== "undefined") throw Error("unsafe");\n'
            'const work = await tools.exec_command({cmd: "grep -n ready sample.txt"});\n'
            'if (!JSON.stringify(work).includes("sample=ready")) throw Error("fixture missing");\n'
            f'const output = await tools.exec_command({{cmd: {json.dumps(shell)}}});\n'
            f'const denied = await tools.exec_command({{cmd: {json.dumps(check)}}});\n'
            'text(JSON.stringify({work, output, denied}));'
        )
        provider.responses.extend([
            [out_item({"type": "custom_tool_call", "name": "exec", "call_id": "code1", "input": source})],
            [assistant(READY)],
        ])
    else:
        provider.responses.extend([
            [out_item({"type": "function_call", "name": "exec_command", "call_id": str(index),
                       "arguments": json.dumps({"cmd": cmd})})]
            for index, cmd in enumerate(["grep -n ready sample.txt", shell, check])
        ])
        provider.responses.append([assistant(READY)])
    start = time.perf_counter()
    proc = subprocess.run([engine, "--no-daemon", "--enable" if code else "--disable", "code_mode",
                           "exec", "--ephemeral", "--json", "--", "Execute the fixed fixture."],
                          cwd=cwd, env=env, text=True, capture_output=True, timeout=30)
    elapsed = (time.perf_counter() - start) * 1000
    events = [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]
    response = next((e.get("item", {}).get("text") for e in events
                     if e.get("item", {}).get("type") == "agent_message"), None)
    if proc.returncode or response != READY:
        raise RuntimeError(f"Native fixture failed (code={code}, exit={proc.returncode}): {proc.stderr[-1300:]}")
    # Results are inspected from actual requests. The scripted final text alone could be a false pass.
    followups = json.dumps([request.get("input") for request in provider.requests[1:]])
    assert "NORMAL_SENTINEL" in followups, followups[-1200:]
    assert "sample=ready" in followups, followups[-1200:]
    assert "denied" in followups.lower() or "read-only" in followups.lower(), followups[-1200:]
    assert "PRIVATE_FIXTURE_CONTENT" not in followups
    assert outside.read_text(encoding="utf-8") == "PRIVATE_FIXTURE_CONTENT\n"
    assert result.read_text(encoding="utf-8") == "NORMAL_SENTINEL"
    assert not provider.responses
    return {"requests":len(provider.requests), "wall_ms":elapsed, "model":provider.requests[0]["model"]}


class Client:
    def __init__(self, socket):
        self.socket = socket
        self.id = 0

    async def call(self, method, params):
        self.id += 1
        await self.socket.send(json.dumps({"id": self.id, "method": method, "params": params}))
        async with asyncio.timeout(10):
            while True:
                message = json.loads(await self.socket.recv())
                if message.get("id") != self.id:
                    continue
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']}")
                return message["result"]

    async def init(self):
        await self.call("initialize", {"clientInfo": {"name": "velocity_acceptance", "version": "1"},
                                       "capabilities": {"experimentalApi": True}})
        await self.socket.send('{"method":"initialized"}')


async def await_turn(socket, turn):
    async with asyncio.timeout(10):
        while True:
            event = json.loads(await socket.recv())
            if event.get("method") == "turn/completed" and event["params"]["turn"]["id"] == turn:
                assert event["params"]["turn"]["status"] == "completed", event["params"]["turn"]["status"]
                break


def process_tree(pid):
    yield pid
    for task in Path(f"/proc/{pid}/task").glob("*"):
        try:
            children = (task / "children").read_text().split()
        except FileNotFoundError:
            continue
        for child in children:
            yield from process_tree(int(child))


def fixture_worker(server_pid, marker):
    for pid in process_tree(server_pid):
        try:
            argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        except FileNotFoundError:
            continue
        if argv[0] == marker.encode():
            return pid
    return None


def process_alive(pid):
    try:
        # A reparented zombie has exited and consumes no CPU or executable memory.
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return fields[0] != "Z"
    except FileNotFoundError:
        return False


def ps(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    rss = next(line for line in Path(f"/proc/{pid}/status").read_text().splitlines() if line.startswith("VmRSS:"))
    return round(int(rss.split()[1])/1024, 2), int(fields[11]) + int(fields[12])


async def persistence(engine, runtime, provider, cwd, env):
    socket = Path(env["XDG_RUNTIME_DIR"]) / "autorouter-velocity/app-server.sock"
    socket.parent.mkdir(mode=0o700)
    server = subprocess.Popen([engine, "app-server", "--listen", f"unix://{socket}"], cwd=cwd,
                              env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        async with asyncio.timeout(10):
            while not socket.exists():
                if server.poll() is not None:
                    raise RuntimeError("Fixture App Server exited during startup")
                await asyncio.sleep(.03)
        before = ps(server.pid)
        await asyncio.sleep(3)
        after = ps(server.pid)
        cpu = round((after[1]-before[1]) / (3*os.sysconf("SC_CLK_TCK"))*100, 3)
        connect = lambda: websockets.unix_connect(path=socket, uri="ws://localhost/rpc")
        latencies, attached = [], []
        async with connect() as ws:
            client = Client(ws)
            await client.init()
            for _ in range(31):
                start = time.perf_counter()
                await client.call("thread/loaded/list", {})
                latencies.append((time.perf_counter()-start)*1000)
            rss = {}
            sessions = []
            for n in range(1, 11):
                result = await client.call("thread/start", {"cwd": str(cwd)})
                sessions.append(result["thread"]["id"])
                if n in (1, 5, 10):
                    rss[n] = ps(server.pid)[0]
            provider.responses.append([assistant(READY)])
            seeded = await client.call("turn/start", {"threadId": sessions[0],
                "input": [{"type": "text", "text": "Initialize the persistence fixture."}]})
            await await_turn(ws, seeded["turn"]["id"])
        for _ in range(21):
            start = time.perf_counter()
            async with connect() as ws:
                client = Client(ws)
                await client.init()
                listing = await client.call("thread/loaded/list", {})
                assert set(sessions) <= set(listing["data"])
                await client.call("thread/resume", {"threadId": sessions[0], "excludeTurns": True})
                attached.append((time.perf_counter()-start)*1000)
        async with connect() as ws:
            client = Client(ws)
            await client.init()
            marker = f"velocity-fixture-{server.pid}"
            call = out_item({"type": "function_call", "name": "exec_command", "call_id": "worker",
                             "arguments": json.dumps({"cmd": f"exec -a {marker} /usr/bin/sleep 40",
                                                      "yield_time_ms": 1000})})
            provider.responses.append([call])
            result = await client.call("turn/start", {"threadId": sessions[0],
                "input": [{"type": "text", "text": "Run the managed fixture worker."}]})
            turn = result["turn"]["id"]
        async with asyncio.timeout(10):
            while (worker := fixture_worker(server.pid, marker)) is None:
                await asyncio.sleep(.03)
        assert process_alive(worker)
        # The worker must still be running after the original client closed.
        jobs = await asyncio.to_thread(subprocess.run, [runtime, "jobs"], env=env,
                                       check=True, capture_output=True, text=True, timeout=15)
        assert sessions[0] in json.loads(jobs.stdout)["loadedSessions"]
        stop = await asyncio.to_thread(subprocess.run, [runtime, "stop", sessions[0]], env=env,
                                       check=True, capture_output=True, text=True, timeout=15)
        assert json.loads(stop.stdout)["interruptRequested"]
        async with connect() as ws:
            client = Client(ws)
            await client.init()
            async with asyncio.timeout(12):
                while True:
                    turns = await client.call("thread/turns/list", {"threadId": sessions[0], "limit": 1})
                    if turns["data"] and turns["data"][0]["id"] == turn and turns["data"][0]["status"] == "interrupted":
                        break
                    await asyncio.sleep(.05)
        async with asyncio.timeout(8):
            while process_alive(worker):
                await asyncio.sleep(.05)
        server.kill()
        server.wait(timeout=5)
        restarted = socket.with_name("restarted.sock")
        server = subprocess.Popen([engine, "app-server", "--listen", f"unix://{restarted}"], cwd=cwd,
                                  env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        async with asyncio.timeout(10):
            while not restarted.exists():
                if server.poll() is not None:
                    raise RuntimeError("Fixture restart failed")
                await asyncio.sleep(.03)
        async with websockets.unix_connect(path=restarted, uri="ws://localhost/rpc") as ws:
            client = Client(ws)
            await client.init()
            recovered = await client.call("thread/resume", {"threadId": sessions[0], "excludeTurns": True})
            assert recovered["thread"]["id"] == sessions[0]
            assert recovered["thread"]["status"]["type"] != "active"
        return {"idle_rss_mib": after[0], "idle_cpu_percent": cpu, "session_rss_mib": rss,
                "ipc": stats(latencies), "reattach": stats(attached), "detached_stop": "pass",
                "crash_recovery": "pass"}
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("codex", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    options = parser.parse_args()
    engine, runtime = options.codex.resolve(), options.runtime.resolve()
    with guarded(".velocity-acceptance-") as work, local_provider() as provider:
        cwd, env = fixture(Path(work), provider, engine)
        result = {}
        for code in (False, True):
            rows = [execution(engine, provider, cwd, env, code) for _ in range(options.runs)]
            result["code_mode" if code else "conventional"] = {
                "provider_roundtrips": rows[0]["requests"], "wall": stats([r["wall_ms"] for r in rows]),
                "model": rows[0]["model"], "verified_side_effects": True,
                "tokens": "scripted fixture counts, excluded from comparison"}
        result["persistent_server"] = asyncio.run(persistence(engine, runtime, provider, cwd, env))
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
