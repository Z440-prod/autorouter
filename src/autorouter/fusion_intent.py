"""What did the operator mean? Decided before any engineering task is scheduled.

Deterministic and conservative: only text that clearly asks for work reaches a frontier provider. Everything
else is answered from stored task state, by an already-running local model, or by asking what was meant.
"""
from contextlib import closing
import json
import re
import time

from . import local_assist

ENGINEERING, INVESTIGATION = "engineering", "investigation"
SPENDS = {ENGINEERING, INVESTIGATION}

CHANGE = (r"fix|implement|add|create|build|write|refactor|remove|delete|rename|update|upgrade|migrate|port|optimi[sz]e|"
          r"improve|resume|continue|finish|complete|prepare|make|integrate|replace|support|harden|debug|resolve|"
          r"repair|extend|convert|document|move|split|merge|bump|wire|enable|disable|rewrite|reduce|increase|apply|"
          r"change|modify|adjust|develop|format|reformat|lint")
LOOK = (r"inspect|investigate|analy[sz]e|review|audit|explain|find|check|run|search|list|diagnose|summari[sz]e|"
        r"identify|examine|execute|verify|test|compare|trace|profile|measure|report|show|give|tell|describe|discover|read|look")
POLITE = re.compile(r"^(?:(?:hey|hi|ok|okay|so|now|also|then|and|please|pls|kindly|just|go ahead and|"
                    r"(?:can|could|would|will) (?:you|u)|i (?:want|need|would like) you to|i'd like you to|let'?s)[ ,]+)+")
QUESTION = re.compile(r"^(?:what|whats|why|how|hows|is|isnt|are|am|did|didnt|does|do|was|were|where|when|which|who|"
                      r"has|have|had|can|could|should|would|will|any|so what)\b")
# Running a tool that rewrites files is a change, even though it starts with "run".
REWRITES = re.compile(r"^(?:run|execute|apply)\b.*(?:\b(?:formatter|autoformat\w*|rustfmt|black|prettier|gofmt|codemod)\b|(?<!\S)--fix\b)")
STATUS = re.compile(
    r"\b(?:happening|going on|status|progress|stuck|frozen|hanging|still (?:running|working|there|going)|"
    r"(?:are|is) (?:you|it|this) (?:done|finished|working|running|alive)|done yet|finished yet|how long|"
    r"how far|eta|update me|any updates?|what are you doing|what(?:'s| is)? (?:it|this) doing|you there|"
    r"what now|whats up|what's up|waiting (?:for|on))\b")
RESULTS = re.compile(
    r"\b(?:results?|outcome|tests? (?:pass|passed|fail|failed)|did (?:it|they|the|you|that)|pass(?:ed)?|fail(?:ed|ure)?|"
    r"errors?|blockers?|what (?:changed|happened|did)|changes? (?:did|were)|diff|tokens?|cost|spent|usage|budget|"
    r"branch|(?:last|previous|latest) (?:task|run)|summary|report|so far|why (?:did|was) it)\b")
CLARIFY = re.compile(r"\b(?:what (?:do|did) you mean|what does (?:that|this|it) mean|which (?:one|file|task)|"
                     r"i don'?t understand|can you clarify|confused|how (?:do|can) i|what can you do|help me understand|"
                     r"what is (?:a |an |the )?(?:/\w+|fusion|autorouter|diagnostic|toolchain|checkpoint))\b")
CHAT = re.compile(r"^(?:hi|hello|hey|yo|thanks?|thank you|thx|ty|cool|nice|great|good|awesome|perfect|ok|okay|k|yes|no|"
                  r"yep|nope|sure|alright|got it|i see|lol|hmm+|wow|bye|good (?:morning|evening|night|job|work))"
                  r"(?: (?:there|you|so much|a lot|thanks))*$")


def normalize(text):
    return re.sub(r"\s+", " ", text.lower().replace("’", "'")).strip(" \t.!?,;:")


def classify(text):
    """command | status | results | clarification | conversation | investigation | engineering | ambiguous"""
    raw = text.strip()
    if raw.startswith("/") and "\n" not in raw and not re.match(r"/\w+/", raw):
        return "command"
    plain = normalize(raw)
    if not plain:
        return "conversation"
    if CHAT.match(plain):
        return "conversation"
    # Judge each sentence or line: "It crashes on empty input. Fix it." contains an instruction.
    sentences = [s for s in (normalize(x) for x in re.split(r"(?<=[.!?;:])\s+|\n+|\b(?:and then|then|and)\b", raw)) if s]
    asks_change = asks_look = False
    for sentence in sentences:
        body = POLITE.sub("", sentence)
        match = re.match(rf"(?:({CHANGE})|({LOOK}))\b\s*(.*)", body)
        # A bare "fix it" or "continue" names no work: it needs a question back, not a task.
        if not match or not re.sub(r"\b(?:it|that|this|them|again|please|now|me|us|on|the)\b", "", match[3]).strip():
            continue
        asks_change |= bool(match[1]) or bool(REWRITES.match(body))
        asks_look |= bool(match[2])
    # "What happened? Fix the test." The later instruction must not be swallowed by the question before it.
    later = [POLITE.sub("", re.sub(r"^after that,? ", "", normalize(x)))
             for x in re.split(r"(?<=[.!?])\s+|\n+", raw)[1:]]
    if any((m := re.match(rf"(?:then )?(?:{CHANGE})\b\s*(.*)", x)) and
           re.sub(r"\b(?:it|that|this|them|again|please|now|me|us|on|the)\b", "", m[1]).strip() for x in later):
        return ENGINEERING
    first = POLITE.sub("", plain)
    short = len(plain.split()) <= 25
    question = bool(QUESTION.match(first)) or (raw.endswith("?") and not (asks_change or asks_look))
    # "show me the status", "check the progress": reading what AutoRouter already knows.
    about_state = short and not asks_change and re.match(
        r"(?:show|tell|give|check|report|list|summari[sz]e|explain)\b(?: me| us)?(?: the| your| a| any)?"
        r"(?: current| last| latest| previous)? "
        r"(?:status|progress|results?|diff|errors?|usage|tokens?|summary|report|blockers?|what|(?:task|run)\b)", first)
    if short and (about_state or question or not (asks_change or asks_look)):
        if CLARIFY.search(plain):
            return "clarification"
        if STATUS.search(plain):
            return "status"
        if RESULTS.search(plain):
            return "results"
    if asks_change and not (question and short and not POLITE.match(plain)):
        return ENGINEERING
    if asks_look and not (question and short and not POLITE.match(plain)):
        return INVESTIGATION
    if re.match(r"(?:how are you|who are you|what are you)\b", plain):
        return "conversation"
    return "ambiguous"


# ---- answers without a frontier provider ------------------------------------------------------------
def stored_tasks(store, limit=10):
    rows = store.db.execute("SELECT state FROM tasks").fetchall()
    states = [json.loads(r[0]) for r in rows]
    return sorted(states, key=lambda s: s.get("updated") or s.get("created") or 0, reverse=True)[:limit]


def describe_task(state, *, live, steps, usage, detail):
    first = state["objective"].strip().splitlines()[0][:100] if state["objective"].strip() else "verification"
    status = state["status"]
    if status == "running" and not live:
        status = "recorded as running, but no process is working on it"
    lines = [f"Task {state['id']}: {status} · {state['strategy']}", f"Objective: {first}"]
    for name, node in state.get("nodes", {}).items():
        lines.append(f"  {name}: {node['status']}" + (f" ({node['provider']})" if node.get("provider") else ""))
    active = [a for a in state["attempts"] if a["status"] == "active"]
    if live and active:
        lines.append("Active now: " + ", ".join(f"{a['provider']} {a.get('model') or ''} on {a['node']}" for a in active))
        lines.append("Tokens for the active call are recorded when it returns.")
    lines.append("Reported tokens: " + ", ".join(
        f"{k} {usage[k] if usage.get(k) is not None else 'unknown'}" for k in ("uncached", "cached", "output"))
        if state["attempts"] else "No provider calls.")
    if state.get("updated"):
        lines.append(f"Last update {max(0, int(time.time() - state['updated']))} s ago.")
    for check in state.get("verification", []):
        lines.append(f"{'PASS' if check['passed'] else 'FAIL'} {' '.join(check['argv'])} (exit {check['exit_code']})")
    if state.get("error"):
        lines.append("Stopped: " + state["error"][:500])
    if detail:
        for name, node in state.get("nodes", {}).items():
            summary = (node.get("handoff") or {}).get("summary")
            if summary:
                lines.append(f"{name} reported: {summary[:1500]}")
        if state.get("branch"):
            lines.append("Branch: " + state["branch"])
        if state.get("integration"):
            lines.append("Changed: " + ", ".join(state["integration"]["changed"][:20]))
    lines += ["Next: " + step for step in steps]
    return "\n".join(lines)


def task_report(store, *, detail, live, steps, totals):
    """live(state) -> bool, steps(state) -> list, totals(attempts) -> dict are supplied by the caller."""
    states = stored_tasks(store)
    real = [s for s in states if not s["objective"].strip() or classify(s["objective"]) not in
            {"status", "results", "clarification", "conversation"}]
    if not states:
        return "No task has run in this repository yet."
    notes = []
    stray = [s for s in states if s not in real and s["status"] in {"paused", "failed", "running"}]
    for state in stray[:2]:
        notes.append(f"Task {state['id']} was started from the message {state['objective'][:40]!r}. "
                     "It is not an engineering task; leave it unresumed.")
    if not real:
        return "\n".join(notes) or "No engineering task has run in this repository yet."
    running = next((s for s in real if live(s)), None)
    chosen = running or real[0]
    text = describe_task(chosen, live=bool(running), steps=[] if running else steps(chosen),
                         usage=totals(chosen["attempts"])["reported_tokens"], detail=detail)
    return "\n".join([text, *notes])


def local_reply(text):
    answer = local_assist.ask(
        {"type": "object", "properties": {"reply": {"type": "string"}}, "required": ["reply"]},
        "You are the small local assistant inside AutoRouter, a coding harness. Reply briefly. You cannot see "
        "tasks, files or results, so never state any. For progress tell the user to ask 'status'; to start work "
        "tell them to type /task followed by the request.", text, max_tokens=160)
    reply = (answer or {}).get("reply")
    return reply.strip()[:800] if isinstance(reply, str) and reply.strip() else None


def answer(text, store, *, live, steps, totals):
    """None when the text should be scheduled as a task, otherwise {kind, title, text}. Never calls a frontier model."""
    kind = classify(text)
    if kind in SPENDS:
        return None
    if kind == "command":
        title, body = "Command", "Commands run in the interactive interface. Type /help to list them."
    elif kind in {"status", "results"}:
        opened = store()
        with closing(opened.db):
            body = task_report(opened, detail=kind == "results", live=live, steps=steps, totals=totals)
        title = "Status · no provider call" if kind == "status" else "Previous results · no provider call"
    elif kind == "ambiguous":
        title = "Not started · no provider call"
        body = ("I did not start a task, because this does not clearly ask for work. Rephrase it as an instruction "
                "(\"fix ...\", \"inspect ...\"), ask \"status\", or run it exactly as written with "
                f"`/task` (CLI: `autorouter run --task ...`).\n\nYour message: {text.strip()[:300]}")
    else:
        local = local_reply(text)
        title = "Local model · free" if local else "No provider call"
        body = local or ("Ask \"status\" or \"what were the results\" about tasks, give an instruction to start "
                         "work, or type /help.")
    return {"kind": kind, "title": title, "text": body}
