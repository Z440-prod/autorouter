"""Synchronous JSON-RPC client for the installed official Codex App Server."""

import json, subprocess, queue, threading, time, sys


class RPC:
    deadline = None
    tool_handler = None  # set by a caller that registered App Server dynamicTools
    def __init__(self, event=None, timeout=180, binary="codex", env=None, *,
                 options=(), cwd=None, interactive=True, max_frame=None):
        self.event = event or (lambda x: None)
        self.interactive = interactive
        self.timeout, self.seq, self.messages = timeout, 0, queue.Queue(maxsize=256)
        self.stopping = threading.Event()
        self.deadline = None
        self.p = subprocess.Popen(
            [binary, "app-server", "--stdio", *options],
            env=env,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )

        def enqueue(message):
            while not self.stopping.is_set():
                try:
                    self.messages.put(message, timeout=0.1)
                    return
                except queue.Full:
                    continue

        def reader():
            try:
                while not self.stopping.is_set():
                    line = self.p.stdout.readline(-1 if max_frame is None else max_frame + 1)
                    if not line or (max_frame is not None and len(line) > max_frame):
                        break
                    try:
                        value = json.loads(line)
                        if (isinstance(value, dict) and ("method" not in value or isinstance(value["method"], str))
                                and isinstance(value.get("params", {}), dict)):
                            enqueue(value)
                    except (ValueError, RecursionError):
                        continue
            except (UnicodeError, OSError):
                pass
            finally:
                enqueue(None)

        self.reader = threading.Thread(target=reader, daemon=True)
        self.reader.start()
        try:
            self.call(
                "initialize",
                {
                    "clientInfo": {"name": "autorouter", "version": "0.1.0"},
                    "capabilities": {"experimentalApi": True},
                },
            )
            self.send({"method": "initialized", "params": {}})
        except BaseException:
            self.close()
            raise

    def send(self, value):
        self.p.stdin.write(json.dumps(value) + "\n")
        self.p.stdin.flush()

    def receive(self, deadline):
        try:
            m = self.messages.get(timeout=max(0.01, deadline - time.monotonic()))
        except queue.Empty:
            raise TimeoutError(
                "Codex request timed out; inspect persisted task before resuming"
            )
        if m is None:
            raise RuntimeError("Codex App Server disconnected")
        if m.get("method") == "item/tool/call" and "id" in m and self.tool_handler:
            params = m.get("params", {})
            ok, text = self.tool_handler(params)
            self.send({"id": m["id"], "result": {
                "success": ok, "contentItems": [{"type": "inputText", "text": text}]}})
            return {"method": "item/tool/answered", "params": params}
        if "method" in m and "id" in m:
            self.event({"method": "approval/pending", "params": m})
            # Explicit interactive decision; unattended clients fail closed.
            interactive = self.interactive and sys.stdin.isatty()
            if interactive and m["method"].endswith("/requestApproval"):
                print("\nCodex approval:", json.dumps(m), file=sys.stderr)
                yes = (
                    input("Approve this operation for this request? [y/N] ").lower()
                    == "y"
                )
            else:
                yes = False
            if m["method"].endswith("/requestApproval") and (
                "commandExecution" in m["method"] or "fileChange" in m["method"]
            ):
                self.send(
                    {
                        "id": m["id"],
                        "result": {"decision": "accept" if yes else "decline"},
                    }
                )
            elif m["method"] == "item/tool/requestUserInput":
                answers = {}
                for question in m["params"].get("questions", []):
                    if interactive:
                        print(question.get("question", ""), file=sys.stderr)
                        options = question.get("options") or []
                        for i, option in enumerate(options):
                            print(f"{i + 1}. {option['label']}", file=sys.stderr)
                        answer = input("Answer (or option number): ")
                        if answer.isdigit() and 1 <= int(answer) <= len(options):
                            answer = options[int(answer) - 1]["label"]
                        answers[question["id"]] = {"answers": [answer]}
                    else:
                        answers[question["id"]] = {"answers": ["Decline"]}
                self.send({"id": m["id"], "result": {"answers": answers}})
            else:
                self.send(
                    {
                        "id": m["id"],
                        "error": {
                            "code": -32601,
                            "message": "Unsupported interactive request; use standard Codex",
                        },
                    }
                )
            self.event(
                {
                    "method": "approval/resolved",
                    "params": {"id": m["id"], "interactive": interactive},
                }
            )
        elif "method" in m:
            self.event(m)
        return m

    def call(self, method, params=None):
        deadline = min(self.deadline or float("inf"), time.monotonic() + self.timeout)
        if time.monotonic() >= deadline:
            raise TimeoutError("Codex RPC deadline expired")
        self.seq += 1
        rid = self.seq
        self.send({"id": rid, "method": method, "params": params or {}})
        while True:
            if time.monotonic() >= deadline:
                raise TimeoutError("Codex RPC deadline expired")
            m = self.receive(deadline)
            if m.get("id") == rid and "method" not in m:
                if "error" in m:
                    raise RuntimeError(json.dumps(m["error"]))
                return m.get("result", {})

    def models(self):
        out = []
        cursor = None
        seen = set()
        while True:
            r = self.call(
                "model/list", {"cursor": cursor, "limit": 100, "includeHidden": False}
            )
            out += r["data"]
            cursor = r.get("nextCursor")
            if not cursor:
                return out
            if cursor in seen:
                raise RuntimeError("Repeated model pagination cursor")
            seen.add(cursor)

    def turn(
        self,
        thread,
        model,
        effort,
        prompt,
        schema=None,
        disabled_plugins=None,
        images=None,
        *,
        options=None,
        control=None,
    ):
        p = {
            "threadId": thread,
            "model": model,
            "effort": effort,
            "input": [{"type": "text", "text": prompt}],
        }
        if images:
            p["input"].extend(
                {"type": "localImage", "path": str(path)} for path in images
            )
        if schema:
            p["outputSchema"] = schema
        if disabled_plugins is not None:
            p["disabledPluginIds"] = disabled_plugins
        p.update(options or {})
        r = self.call("turn/start", p)
        tid = r["turn"]["id"]
        text = []
        deadline = min(self.deadline or float("inf"), time.monotonic() + self.timeout)
        try:
            steer_id = None
            while True:
                if time.monotonic() >= deadline:
                    raise TimeoutError("Codex turn exceeded its deadline")
                if control is not None:
                    instruction = control()
                    if instruction:
                        self.seq += 1
                        steer_id = self.seq
                        self.send({"method": "turn/steer", "id": steer_id, "params": {
                            "threadId": thread, "expectedTurnId": tid,
                            "input": [{"type": "text", "text": instruction}],
                        }})
                try:
                    m = self.receive(min(deadline, time.monotonic() + 0.25) if control else deadline)
                except TimeoutError:
                    if control is not None and time.monotonic() < deadline:
                        continue
                    raise
                if steer_id is not None and m.get("id") == steer_id and "method" not in m:
                    if "error" in m:
                        self.event({"method": "steer/rejected", "params": {"threadId": thread}})
                    steer_id = None
                q = m.get("params", {})
                if q.get("threadId") != thread:
                    continue
                if q.get("turnId") not in (None, tid):
                    continue
                if (
                    m.get("method") == "item/completed"
                    and isinstance(q.get("item"), dict)
                    and q["item"].get("type") == "agentMessage"
                    and isinstance(q["item"].get("text"), str)
                    and q["item"].get("phase") != "commentary"
                ):
                    text.append(q["item"]["text"])
                turn = q.get("turn")
                if m.get("method") == "turn/completed" and isinstance(turn, dict) and turn.get("id") == tid:
                    if turn.get("status") != "completed":
                        raise RuntimeError(json.dumps(turn))
                    return "\n".join(text)
        except (KeyboardInterrupt, TimeoutError):
            self.deadline = time.monotonic() + 1
            try:
                self.call("turn/interrupt", {"threadId": thread, "turnId": tid})
            except (OSError, RuntimeError, TimeoutError, ValueError):
                pass
            raise

    def close(self):
        self.stopping.set()
        self.p.terminate()
        try:
            self.p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait()
        self.p.stdin.close()
        self.reader.join(timeout=1)
        if not self.reader.is_alive():
            self.p.stdout.close()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()
