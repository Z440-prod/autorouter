"""Bounded provider-neutral task graphs and engineering receipts."""

import json
import re

from .fusion_git import MAX_FILE, path_name, protected, scope_conflict
from .memory import SECRET
from .routing import schema, validate


STR = {"type": "string"}


def array(item):
    return {"type": "array", "items": item}


PLAN = schema({"tasks": array(schema({"id": STR, "objective": STR,
                                      "files": array(STR), "depends_on": array(STR)}))})
HANDOFF = schema({
    "summary": STR,
    "edits": array(schema({"path": STR, "action": STR, "text": STR})),
    "findings": array(STR),
    "evidence": array(schema({"path": STR, "quote": STR})),
    "blockers": array(STR),
    "next_action": STR,
    "help_request": schema({"objective": STR, "files": array(STR)}),
})
SUMMARY = schema({"summary": STR})


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)


def decode(text, spec):
    if not isinstance(text, str) or len(text.encode()) > 260_000 or SECRET.search(text):
        raise ValueError("Malformed, oversized, or credential-like structured response")
    def reject_duplicate(pairs):
        result = dict(pairs)
        if len(result) != len(pairs):
            raise ValueError("Duplicate structured result keys")
        for value in result.values():
            if isinstance(value, str) and SECRET.search(value):
                raise ValueError("Credential-like structured result")
        return result
    value = validate(json.loads(text, object_pairs_hook=reject_duplicate), spec)
    pending = [value]
    while pending:
        item = pending.pop()
        if isinstance(item, dict):
            pending.extend(item.values())
        elif isinstance(item, list):
            pending.extend(item)
        elif isinstance(item, str) and SECRET.search(item):
            raise ValueError("Credential-like structured result")
    return value


def graph(data, files, rules):
    validate(data, PLAN)
    nodes = data["tasks"]
    if not 1 <= len(nodes) <= 6 or not all(
        re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", n["id"]) and n["id"] not in {"plan", "summary", "help", "repair"}
        and 0 < len(n["objective"]) <= 900 and not SECRET.search(n["objective"])
        and len(n["files"]) <= 16 and len(n["depends_on"]) <= 5 for n in nodes
    ):
        raise ValueError("Task graph exceeds its size or identifier policy")
    ids = {n["id"] for n in nodes}
    if len(ids) != len(nodes):
        raise ValueError("Duplicate subtask ID")
    claimed, complete = set(), set()
    for node in nodes:
        if not set(node["depends_on"]) <= ids:
            raise ValueError("Unknown subtask dependency")
        for path in node["files"]:
            path_name(path)
            if path not in files or any(scope_conflict(path, p) for p in claimed) or protected(path, rules):
                raise ValueError("Task graph has overlapping or unauthorized file ownership")
            claimed.add(path)
    while True:
        ready = {n["id"] for n in nodes if set(n["depends_on"]) <= complete}
        if ready == complete:
            break
        complete = ready
    if complete != ids:
        raise ValueError("Task graph has a dependency cycle")
    return nodes


def handoff(text, node, source):
    data = decode(text, HANDOFF)
    if (len(data["summary"]) > 1300 or len(data["next_action"]) > 600
            or any(len(data[key]) > 8 or any(len(x) > 400 for x in data[key])
                   for key in ("findings", "blockers"))
            or len(data["edits"]) > len(node["files"]) or len(data["evidence"]) > 8):
        raise ValueError("Handoff exceeds field limits")
    edits, evidence, seen = [], [], set()
    for edit in data["edits"]:
        path, action, content = edit["path"], edit["action"], edit["text"]
        if (path not in node["files"] or path in seen or action not in {"write", "delete"}
                or (action == "delete" and content) or "\x00" in content
                or len(content.encode()) > MAX_FILE or SECRET.search(content)):
            raise ValueError("Unowned, duplicate, or invalid edit proposal")
        seen.add(path)
        edits.append({"path": path, "text": content if action == "write" else None})
    for item in data["evidence"]:
        quote, path = item["quote"], item["path"]
        record = source.get(path, {})
        supplied = [record.get("text") or "", *(part["text"] for part in record.get("excerpts", []))]
        if 0 < len(quote) <= 500 and any(quote in part for part in supplied):
            evidence.append({**item, **{k: source[path][k] for k in ("blob", "sha256") if k in source[path]}})
    data.update(edits=edits, evidence=evidence)
    help_request = data["help_request"]
    if (len(help_request["objective"]) > 600 or len(help_request["files"]) > 2
            or not set(help_request["files"]) <= source.keys()
            or (help_request["objective"] and not data["blockers"])
            or (not help_request["objective"] and help_request["files"])):
        raise ValueError("Invalid delegation request")
    return data


REVIEW = schema({"findings": array(schema({
    "path": STR, "symbol": STR, "problem": STR, "quote": STR, "severity": STR,
    "resolution": STR, "verification": STR,
}))})


def review_findings(text, source):
    findings = decode(text, REVIEW)["findings"]
    if len(findings) > 8:
        raise ValueError("Too many review findings")
    accepted, seen = [], set()
    for finding in findings:
        path, symbol, quote = (finding[key] for key in ("path", "symbol", "quote"))
        content = source.get(path, {}).get("text") or ""
        identity = (path, symbol, quote)
        if (identity in seen or not re.fullmatch(r"[\w.:-]{1,120}", symbol)
                or not all(0 < len(finding[key].strip()) <= 500 for key in
                           ("problem", "quote", "resolution", "verification"))
                or finding["severity"] not in {"low", "medium", "high", "critical"}
                or quote not in content or symbol not in content):
            continue
        seen.add(identity)
        accepted.append({**finding, "blob": source[path].get("blob")})
    return {"findings": accepted, "rejected": len(findings) - len(accepted)}
