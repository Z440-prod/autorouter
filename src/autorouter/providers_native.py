"""The provider adapters that run in the Rust helper (`autorouter-runtime provider`).

Same surface as the classes in providers.py, which remain the fallback when no runtime binary is
available or AUTOROUTER_NATIVE_PROVIDERS=0.
"""
import json
import os
import queue
import subprocess
import threading
import time

from .providers import (Anthropic, Codex, Local, ProviderError, Reply, codex_env, local_url,
                        native_binary)


def helper():
    """The runtime binary to use, or None for the Python adapters."""
    binary = os.environ.get("AUTOROUTER_ROUTE_BINARY")
    if os.environ.get("AUTOROUTER_NATIVE_PROVIDERS") == "0" or not binary or not os.access(binary, os.X_OK):
        return None
    return binary


class Native:
    workbench = None
    process = None
    emit = staticmethod(lambda event: None)

    def __init__(self):
        self.usage = {}

    def environment(self):
        return codex_env()

    def start(self):
        if self.process and self.process.poll() is None:
            return
        self.process = subprocess.Popen(
            [helper(), "provider"], env=self.environment(), stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
            start_new_session=True)
        self.messages = queue.Queue()

        def reader(stream, messages):
            for line in stream:
                messages.put(line)
            messages.put(None)

        threading.Thread(target=reader, args=(self.process.stdout, self.messages), daemon=True).start()

    def send(self, value):
        self.process.stdin.write(json.dumps(value) + "\n")
        self.process.stdin.flush()

    def close(self):
        process, self.process = self.process, None
        if not process:
            return
        try:
            process.stdin.close()  # the helper stops its engine and exits
            process.wait(timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            process.kill()
            process.wait()
        process.stdout.close()

    def request(self, message, *, control=None, timeout=60):
        """Send one operation and serve its events and tool calls until it answers."""
        self.start()
        deadline = time.monotonic() + timeout + 15  # the helper enforces the real limit
        try:
            self.send(message)
            while True:
                if control:
                    instruction = control()
                    if instruction:
                        self.send({"steer": instruction})
                try:
                    line = self.messages.get(timeout=.25)
                except queue.Empty:
                    if time.monotonic() > deadline:
                        self.close()
                        raise TimeoutError("Provider helper exceeded its deadline")
                    continue
                if line is None:
                    self.close()
                    raise ProviderError("Provider helper stopped", kind="process_exit")
                data = json.loads(line)
                if "event" in data:
                    if data["event"].get("kind") == "session":
                        self.thread = data["event"]["thread"]
                    self.emit(data["event"])
                elif "usage" in data:
                    self.usage = data["usage"]
                elif "tool" in data:
                    params = data["tool"]
                    self.send({"tool": list(self.workbench.call(params.get("tool"), params.get("arguments")))})
                elif "error" in data:
                    error = data["error"]
                    raise ProviderError(error["message"], limited=error["limited"], reset=error["reset"],
                                        thread=error["thread"], kind=error["kind"], usage=error["usage"])
                else:
                    return data["ok"]
        except KeyboardInterrupt:
            self.cancel()
            raise
        except BrokenPipeError as error:
            self.close()
            raise ProviderError("Provider helper stopped", kind="process_exit") from error

    def cancel(self):
        """Let the turn be interrupted at the provider, then stop the helper either way."""
        try:
            self.send({"cancel": True})
            end = time.monotonic() + 2
            while time.monotonic() < end:
                line = self.messages.get(timeout=max(.01, end - time.monotonic()))
                if line is None or '"ok"' in line[:8] or line.startswith('{"error"'):
                    break
        except (OSError, ValueError, queue.Empty):
            pass
        self.close()


class NativeCodex(Native):
    name, capabilities, concurrency = Codex.name, Codex.capabilities, Codex.concurrency

    def __init__(self, *, transport="app-server", timeout=180, emit=None):
        super().__init__()
        self.binary = native_binary("codex")
        self.transport, self.timeout = transport, timeout
        if emit:
            self.emit = emit
        self.active = None

    def environment(self):
        env = codex_env()
        if "AUTOROUTER_REASONING_SUMMARY" in os.environ:
            env["AUTOROUTER_REASONING_SUMMARY"] = os.environ["AUTOROUTER_REASONING_SUMMARY"]
        return env

    def operation(self, **fields):
        return {"provider": "openai", "binary": self.binary, "transport": self.transport,
                "adapterTimeout": self.timeout, **fields}

    def status(self, *, models=True):
        return self.request(self.operation(op="status", models=models), timeout=max(20, self.timeout) * 4)

    def run(self, prompt, schema, model, effort, max_output, *, thread=None, control=None, timeout=None):
        limit = timeout or self.timeout
        self.usage, self.thread = {}, thread
        tools = self.workbench.specs if self.workbench else None
        self.active = True
        try:
            reply = self.request(self.operation(
                op="run", prompt=prompt, schema=schema, model=model, effort=effort, maxOutput=max_output,
                thread=thread, timeout=limit, tools=tools), control=control, timeout=limit)
        except KeyboardInterrupt as error:
            raise ProviderError(str(error), thread=self.thread, kind="cancelled", usage=self.usage) from error
        except ProviderError as error:
            self.close()
            raise error
        finally:
            self.active = None
        return Reply(reply["text"], reply["usage"], reply["thread"])


class NativeText(Native):
    concurrency = 1

    def operation(self, **fields):
        return {"provider": self.name, **fields}

    def status(self, *, models=True):
        return self.request(self.operation(op="status", models=models))

    def models(self):
        return self.request(self.operation(op="models"))

    def run(self, prompt, schema, model, effort, max_output, *, thread=None, control=None, timeout=None):
        limit = timeout or 180
        reply = self.request(self.operation(
            op="run", prompt=prompt, schema=schema, model=model, effort=effort,
            maxOutput=max_output, timeout=limit), control=control, timeout=limit)
        return Reply(reply["text"], reply["usage"])


class NativeLocal(NativeText):
    name, auth, capabilities = Local.name, Local.auth, Local.capabilities

    def __init__(self, url):
        super().__init__()
        self.url = local_url(url)

    def environment(self):
        return {"PATH": os.defpath, "LANG": "C.UTF-8"}

    def operation(self, **fields):
        return {"provider": "local", "url": self.url, **fields}


class NativeAnthropic(NativeText):
    name, auth, capabilities = Anthropic.name, Anthropic.auth, Anthropic.capabilities

    def environment(self):
        # The key reaches only this helper, never a tool, a verifier or another provider.
        keep = ("ANTHROPIC_API_KEY", "AUTOROUTER_ANTHROPIC_ENDPOINT")
        return {"PATH": os.defpath, "LANG": "C.UTF-8",
                **{name: os.environ[name] for name in keep if name in os.environ}}


def openai(**options):
    return NativeCodex(**options) if helper() else Codex(**options)


def local(url):
    return NativeLocal(url) if helper() else Local(url)


def anthropic():
    return NativeAnthropic() if helper() else Anthropic()
