#!/usr/bin/python3
"""Replay a verified Fusion proposal through ANC-Bench's offline command contract."""

import base64
import hashlib
import json
from pathlib import Path
import re
import sys


def revision(value):
    return bool(re.fullmatch(r"[a-f0-9]{40}|[a-f0-9]{64}", value))


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def pack(report_path, task):
    # Packing happens in the trusted checkout. Replay uses only the sandbox's public task.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
    from autorouter.fusion_git import Project, repository

    report = json.loads(Path(report_path).read_text())
    base, commit = report["base"], report["integration"]["commit"]
    checks = [r for r in report["verification"] if r["revision"] == commit]
    if (report["status"] != "verified" or not checks
            or not revision(base) or not revision(commit)
            or not all(v["exit_code"] == 0 and v.get("passed", True) for v in checks)):
        raise ValueError("A verified, unchanged Fusion receipt is required")
    root = repository()
    before = Project(root, base)
    after = Project(root, commit)
    edits = []
    for path in report["integration"]["changed"]:
        old, new = before.read(path)["text"], after.read(path)["text"]
        if not old or new is None or old == new:
            raise ValueError("ANC-Bench replay supports replacements of existing nonempty files")
        edits.append({"path": path, "before_sha256": digest(old), "new": new})
    if not 1 <= len(edits) <= 8:
        raise ValueError("Provide 1 to 8 replacements")
    raw = json.dumps({"id": task, "revision": base, "edits": edits}, separators=(",", ":")).encode()
    if len(raw) > 32_000:
        raise ValueError("Replay package exceeds its command argument size limit")
    print(base64.urlsafe_b64encode(raw).decode())


def replay(package, task):
    if len(package) > 44_000:
        raise ValueError("Replay package exceeds its size limit")
    receipt = json.loads(base64.b64decode(package.encode(), altchars=b"-_", validate=True))
    if (task["id"] != receipt["id"] or task["revision"] != receipt["revision"]
            or task["kind"] != "repository" or not revision(receipt["revision"])):
        raise ValueError("Replay receipt does not match the public benchmark task")
    edits, seen = [], set()
    for change in receipt["edits"]:
        path = change["path"]
        old, new = task["texts"].get(path), change["new"]
        if (path in seen or not isinstance(old, str) or not old or not isinstance(new, str)
                or digest(old) != change["before_sha256"] or old == new):
            raise ValueError("Replay receipt does not match the public source projection")
        seen.add(path)
        edits.append({"path": path, "old": old, "new": new})
    if not 1 <= len(edits) <= 8:
        raise ValueError("Invalid replacement count")
    return {"edits": edits}


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "pack":
        pack(*sys.argv[2:])
    elif len(sys.argv) == 2:
        print(json.dumps(replay(sys.argv[1], json.loads(sys.stdin.buffer.read(1_000_001)))))
    else:
        raise ValueError("Usage: anc-bench-fusion.py pack REPORT TASK | RECEIPT")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"Fusion replay: {error}")
