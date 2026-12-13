"""The Rust provider adapters must behave like the Python ones they replace."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

from autorouter import providers, providers_native

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(os.environ.get("AUTOROUTER_TEST_RUNTIME")
              or ROOT / "runtime/target/release/autorouter-runtime")
FAKE = ROOT / "tests/fixtures/fake_codex.py"
SCHEMA = {"type": "object"}
LIMITS = {"ordinaryUsageAllowed": True, "rateLimits": {
    "primary": {"usedPercent": 5, "windowDurationMins": 300, "resetsAt": 10},
    "credits": {"hasCredits": False, "unlimited": False}}}


def note(method, **params):
    return {"notify": {"method": method, "params": params}}


def finished(status="completed", **turn):
    return note("turn/completed", turn={"id": "turn-1", "status": status, **turn})


def answer(text):
    return note("item/completed", item={"type": "agentMessage", "text": text})


def usage(**total):
    return note("thread/tokenUsage/updated", tokenUsage={"total": total, "last": total})


class Bench:
    def __init__(self):
        self.specs = [{"name": "read_file"}]
        self.calls = []

    def call(self, tool, arguments):
        self.calls.append((tool, arguments))
        return True, "file contents"


def observe(function, events):
    """The outcome as Fusion records it, including its mapping of unexpected exceptions."""
    try:
        value = function()
        if isinstance(value, providers.Reply):
            value = {"text": value.text, "usage": value.usage, "thread": value.thread}
        return {"ok": value, "events": events}
    except providers.ProviderError as error:
        reset = None if error.reset is None else round(error.reset - time.time(), -1)
        return {"error": str(error), "kind": error.kind, "limited": error.limited, "reset": reset,
                "thread": error.thread, "usage": error.usage, "events": events}
    except (OSError, ValueError, RuntimeError, KeyError, TypeError, IndexError) as error:
        return {"error": "Invalid or unavailable provider response",
                "kind": "timeout" if isinstance(error, TimeoutError) else "invalid_output",
                "limited": False, "reset": None, "thread": None, "usage": {}, "events": events}


@unittest.skipUnless(BINARY.is_file(), "build the runtime first: cargo build --release")
class ProviderContract(unittest.TestCase):
    maxDiff = None

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        env = patch.dict(os.environ, {
            "AUTOROUTER_ROUTE_BINARY": str(BINARY), "AUTOROUTER_OFFICIAL_CODEX": str(FAKE),
            "HOME": str(self.directory), "CODEX_HOME": str(self.directory)})
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("AUTOROUTER_NATIVE_PROVIDERS", None)

    # OpenAI

    def openai(self, native, script, calls, *, transport="app-server", bench=None, config=None):
        (self.directory / "scenario.json").write_text(json.dumps({"limits": LIMITS, **script}))
        (self.directory / "log.jsonl").write_text("")
        (self.directory / "config.toml").write_text(config or '[mcp_servers.tools]\ncommand = "x"\n')
        events = []
        kind = providers_native.NativeCodex if native else providers.Codex
        adapter = kind(transport=transport, timeout=20, emit=events.append)
        adapter.workbench = bench
        try:
            outcomes = [observe(lambda: call(adapter), events) for call in calls]
        finally:
            adapter.close()
        log = [json.loads(line) for line in (self.directory / "log.jsonl").read_text().splitlines()]
        return {"outcomes": outcomes, "wire": log, "tools": bench.calls if bench else None,
                "usage": adapter.usage if "error" not in outcomes[-1] else None}

    def both(self, script, calls=None, **options):
        calls = calls or [self.turn()]
        bench = options.pop("bench", None)
        results = [self.openai(native, script, calls, bench=bench() if bench else None, **options)
                   for native in (False, True)]
        self.assertEqual(results[1], results[0])
        return results[1]

    @staticmethod
    def turn(thread=None, control=None, timeout=10):
        return lambda adapter: adapter.run("Do it", SCHEMA, "gpt-x", "high", 100, thread=thread,
                                           control=control, timeout=timeout)

    def test_status_and_model_catalog(self):
        result = self.both({}, [lambda a: a.status(), lambda a: a.status(models=False)])
        self.assertTrue(result["outcomes"][0]["ok"]["automatic"])

    def test_turn_streams_events_and_reports_usage(self):
        steps = [note("item/started", item={"type": "commandExecution"}),
                 note("item/agentMessage/delta", delta='{"summary": "Fixing'),
                 note("item/reasoning/summaryTextDelta", delta="thinking"),
                 note("item/commandExecution/outputDelta", delta="out"),
                 note("item/fileChange/patchUpdated", changes=[{"path": "a.py"}]),
                 note("account/rateLimits/updated", rateLimits=LIMITS["rateLimits"]),
                 usage(inputTokens=12, outputTokens=3, cachedInputTokens=4),
                 answer('{"summary":"done"}'), finished()]
        result = self.both({"turn": steps})
        self.assertEqual(result["outcomes"][0]["ok"]["usage"], {"input": 12, "output": 3, "cached": 4})

    def test_mediated_tools_keep_the_thread_and_count_each_turn(self):
        steps = [{"request": {"id": 90, "method": "item/tool/call",
                              "params": {"tool": "read_file", "arguments": {"path": "a"}}}},
                 {"request": {"id": 91, "method": "item/tool/call",
                              "params": {"tool": "x", "namespace": "other"}}},
                 usage(inputTokens=20, outputTokens=5, cachedInputTokens=0),
                 answer("ok"), finished()]
        self.both({"turn": steps}, [self.turn(), self.turn(thread="thread-1")], bench=Bench)

    def test_resume_of_a_saved_thread(self):
        self.both({"turn": [answer("ok"), finished()]}, [self.turn(thread="thread-1")])
        self.both({"errors": {"thread/resume": {"code": 1, "message": "gone"}}},
                  [self.turn(thread="thread-1")])

    def test_approvals_and_questions_are_declined(self):
        steps = [{"request": {"id": 1001, "method": "item/commandExecution/requestApproval"}},
                 {"request": {"id": 1002, "method": "item/tool/requestUserInput",
                              "params": {"questions": [{"id": "q"}]}}},
                 {"request": {"id": 1003, "method": "item/permissions/requestApproval"}},
                 answer("ok"), finished()]
        self.both({"turn": steps})

    def test_provider_failures_are_classified(self):
        for info, kind in (("usageLimitExceeded", "subscription_exhausted"),
                           ("429 too many requests", "rate_limit"),
                           ("contextWindowExceeded", "context_exhausted"),
                           ("something new", "provider")):
            with self.subTest(info):
                result = self.both({"turn": [finished("failed", error={"message": info})]})
                self.assertEqual(result["outcomes"][0]["kind"], kind)
        self.both({"turn": [{"exit": True}]})

    def test_spend_and_configuration_refusals_send_no_turn(self):
        credits = {**LIMITS, "rateLimits": {**LIMITS["rateLimits"], "credits": {"hasCredits": True}}}
        for script in ({"limits": credits}, {"account": None},
                       {"config": {"model_provider": "other"}},
                       {"config": {"mcp_servers": {"tools": {}}}},
                       {"errors": {"config/read": {"message": "broken"}}}):
            with self.subTest(script):
                result = self.both(script)
                self.assertNotIn("turn/start", [m.get("method") for m in result["wire"]])

    def test_timeout_and_cancellation_interrupt_the_turn(self):
        steps = [{"read": True}]
        self.both({"turn": steps}, [self.turn(timeout=1)])

        def stop():
            def control():
                control.ticks += 1
                if control.ticks > 4:
                    raise providers.Interrupted("cancel requested by operator")
            control.ticks = 0
            return control

        result = self.both({"turn": steps}, [lambda a: self.turn(control=stop())(a)])
        self.assertEqual(result["outcomes"][0]["kind"], "cancelled")
        self.assertIn({"received": "turn/interrupt"}, result["wire"])

    def test_steering_reaches_the_running_turn(self):
        def steer():
            def control():
                control.ticks += 1
                return "Also add tests" if control.ticks == 3 else None
            control.ticks = 0
            return control

        result = self.both({"turn": [{"read": True}, answer("ok"), finished()]},
                           [lambda a: self.turn(control=steer())(a)])
        self.assertIn({"received": "turn/steer"}, result["wire"])

    def test_exec_transport(self):
        events = [{"type": "item.completed", "item": {"type": "agent_message", "text": "done"}},
                  {"type": "turn.completed", "usage": {"input_tokens": 3, "output_tokens": 2}}]
        self.both({"exec": events}, transport="exec")
        self.both({"exec": [], "execExit": 1}, transport="exec")
        self.both({"exec": []}, transport="exec")

    # Loopback and Anthropic HTTP

    def server(self, responses, sent):
        class Handler(BaseHTTPRequestHandler):
            def reply(self):
                raw = self.rfile.read(int(self.headers.get("content-length", 0)))
                sent.append({"path": self.path, "body": json.loads(raw) if raw else None,
                             "headers": {k: self.headers.get(k) for k in
                                         ("content-type", "x-api-key", "anthropic-version")}})
                status, body, headers = responses.pop(0)
                self.send_response(status)
                for name, value in headers.items():
                    self.send_header(name, value)
                self.end_headers()
                self.wfile.write(body if isinstance(body, bytes) else json.dumps(body).encode())

            do_GET = do_POST = reply

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_address[1]}/v1"

    def http(self, name, responses, call):
        results = []
        for native in (False, True):
            sent = []
            url = self.server(list(responses), sent)
            if name == "local":
                adapter = (providers_native.NativeLocal if native else providers.Local)(url)
            elif native:
                os.environ["AUTOROUTER_ANTHROPIC_ENDPOINT"] = url
                adapter = providers_native.NativeAnthropic()
            else:
                adapter = type("Fake", (providers.Anthropic,), {"endpoint": url})()
            try:
                outcome = observe(lambda: call(adapter), [])
            finally:
                adapter.close()
            results.append({"outcome": outcome, "sent": sent})
        self.assertEqual(results[1], results[0])
        return results[1]["outcome"]

    @staticmethod
    def ask(model="m"):
        return lambda a: a.run("Do it", SCHEMA, model, None, 64, timeout=10)

    def test_local_adapter(self):
        good = {"choices": [{"message": {"content": "{}"}}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 2}}
        self.http("local", [(200, good, {})], self.ask())
        self.http("local", [(200, {"data": [{"id": "qwen"}, {"id": "x:cloud"}]}, {})],
                  lambda a: a.status())
        for response in ((500, {}, {}), (200, b"not json", {}), (200, {}, {}), (302, {}, {"location": "/x"})):
            with self.subTest(response):
                self.http("local", [response], self.ask())
        self.http("local", [], self.ask("llama-cloud"))

    def test_anthropic_adapter(self):
        os.environ["ANTHROPIC_API_KEY"] = "sk-ant-api03-test"
        good = {"content": [{"type": "text", "text": "a"}, {"type": "other"}, {"type": "text", "text": "b"}],
                "usage": {"input_tokens": 5, "cache_read_input_tokens": 3, "output_tokens": 2}}
        self.assertEqual(self.http("anthropic", [(200, good, {})], self.ask())["ok"]["text"], "ab")
        page = {"data": [{"id": "claude-x", "capabilities": None}], "has_more": True, "last_id": "claude-x"}
        self.http("anthropic", [(200, page, {}), (200, {"data": [], "has_more": False}, {})],
                  lambda a: a.models())
        for status in (401, 404, 429, 500, 529):
            with self.subTest(status):
                self.http("anthropic", [(status, {}, {"retry-after": "60"})], self.ask())
        os.environ["ANTHROPIC_API_KEY"] = "not-a-console-key"
        self.assertIn("ANTHROPIC_API_KEY", self.http("anthropic", [], self.ask())["error"])


if __name__ == "__main__":
    unittest.main()
