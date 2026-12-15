#!/usr/bin/env python3
"""A scripted official client: `app-server` over stdio and `exec`. It reads its script from
$CODEX_HOME/scenario.json and records what it was sent in $CODEX_HOME/log.jsonl."""
import json
import os
from pathlib import Path
import sys
import time

HOME = Path(os.environ["CODEX_HOME"])
SCRIPT = json.loads((HOME / "scenario.json").read_text())


def log(value):
    with (HOME / "log.jsonl").open("a") as stream:
        stream.write(json.dumps(value) + "\n")


def send(value):
    print(json.dumps(value), flush=True)


def note(method, **params):
    send({"method": method, "params": {"threadId": "thread-1", **params}})


def turn_events(steps):
    for step in steps:
        kind, value = next(iter(step.items()))
        if kind == "notify":
            note(value["method"], **{"turnId": "turn-1", **value.get("params", {})})
        elif kind == "request":
            send({"id": value["id"], "method": value["method"],
                  "params": {"threadId": "thread-1", "turnId": "turn-1", **value.get("params", {})}})
            log({"answer": json.loads(sys.stdin.readline())})
        elif kind == "sleep":
            time.sleep(value)
        elif kind == "exit":
            sys.exit(0)
        elif kind == "read":
            log({"received": json.loads(sys.stdin.readline())["method"]})


def main():
    if "exec" in sys.argv:
        prompt = sys.stdin.read()
        log({"exec": [a for a in sys.argv[1:] if not a.startswith("/")], "prompt": prompt})
        for event in SCRIPT.get("exec", []):
            print(json.dumps(event))
        sys.exit(SCRIPT.get("execExit", 0))
    log({"argv": sys.argv[1:], "env": sorted(k for k in os.environ if k != "LC_CTYPE")})
    if SCRIPT.get("parent"):
        log({"parent": Path(f"/proc/{os.getppid()}/cmdline").read_text().split("\0")[:2]})
    for line in sys.stdin:
        message = json.loads(line)
        method, ident = message.get("method"), message.get("id")
        params = dict(message.get("params") or {})
        params.pop("cwd", None)  # a fresh private directory every time
        log({"method": method, "params": params})
        if ident is None:
            continue
        if method in SCRIPT.get("errors", {}):
            send({"id": ident, "error": SCRIPT["errors"][method]})
            continue
        result = {"initialize": {}, "config/read": {"config": SCRIPT.get("config", {})},
                  "account/read": {"account": SCRIPT.get("account", {"type": "chatgpt", "planType": "pro"})},
                  "account/rateLimits/read": SCRIPT["limits"],
                  "model/list": {"data": [{"model": "gpt-x", "isDefault": True, "secret": 1,
                                           "supportedReasoningEfforts": []}]},
                  "thread/start": {"thread": {"id": "thread-1"}}, "thread/resume": {},
                  "turn/start": {"turn": {"id": "turn-1"}}, "turn/steer": {}, "turn/interrupt": {}}.get(method, {})
        send({"id": ident, "result": result})
        if method == "turn/start" and "answers" in SCRIPT:
            task = json.loads(params["input"][0]["text"])["task"]
            answer = SCRIPT["answers"][task]
            if "reply" in answer:  # an agentic turn: use the offered tools first
                for number, call in enumerate(answer["calls"]):
                    send({"id": f"tool-{number}", "method": "item/tool/call",
                          "params": {"threadId": call.get("thread", "thread-1"), "turnId": "turn-1",
                                     "namespace": call.get("namespace"), "tool": call["tool"],
                                     "arguments": call["args"]}})
                    log({"answer": json.loads(sys.stdin.readline())})
                answer = answer["reply"]
            note("item/completed", turnId="turn-1", item={"type": "agentMessage", "text": json.dumps(answer)})
            note("turn/completed", turn={"id": "turn-1", "status": "completed"})
        elif method == "turn/start":
            turn_events(SCRIPT.get("turn", []))


main()
