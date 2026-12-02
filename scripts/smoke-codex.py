#!/usr/bin/env python3
"""Live Codex streaming and session-resume smoke test. Makes exactly two included-use turns.

usage: smoke-codex.py OUT.json --authorize"""
import json
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
from autorouter.fusion_protocol import SUMMARY  # noqa: E402
from autorouter.providers import Codex          # noqa: E402


def turn(model, effort, prompt, thread=None):
    codex, events, started = Codex(timeout=120), [], time.monotonic()
    codex.emit = lambda e: events.append((round(time.monotonic() - started, 2), e))
    try:
        reply = codex.run(prompt, SUMMARY, model, effort, 800, thread=thread, timeout=120)
    finally:
        codex.close()
    text = [(at, e) for at, e in events if e["kind"] == "assistant-text"]
    return reply, {"seconds": round(time.monotonic() - started, 2), "usage": reply.usage,
                   "event_kinds": sorted({e["kind"] for _, e in events}), "assistant_text_events": len(text),
                   "first_text_at_s": text[0][0] if text else None, "reply": reply.text[:400]}


def main(out):
    probe = Codex()
    try:
        model = next((m for m in probe.status()["models"] if m.get("isDefault")))["model"]
    finally:
        probe.close()
    first, a = turn(model, "low", "Remember the label HARBOR-17. In summary, explain in three sentences why file "
                                  "ownership prevents conflicting edits, and end with the label.")
    # A new process resumes the saved thread: only server-side history can supply the label.
    second, b = turn(model, "low", "In summary, state only the label I asked you to remember.", thread=first.thread)
    result = {"model": model, "first": a, "resumed": b, "same_thread": first.thread == second.thread,
              "label_recalled": "HARBOR-17" in second.text}
    Path(out).write_text(json.dumps(result, indent=1) + "\n")
    print(json.dumps(result, indent=1))


if __name__ == "__main__":
    if sys.argv[2:] != ["--authorize"]:
        sys.exit(__doc__)
    main(sys.argv[1])
