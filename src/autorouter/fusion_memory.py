"""Publish an operator-requested, content-addressed Obsidian task receipt."""

import hashlib
import json
import os
from pathlib import Path
import tempfile

from .memory import SECRET
from .universal import workspace_dir


def remember(root, state):
    profile = json.loads((workspace_dir(root) / "profile.json").read_text())
    if profile.get("root") != str(root) or not profile.get("vault"):
        raise ValueError("Configure a project vault with autorouter workspace")
    vault = Path(profile["vault"])
    if vault.resolve(strict=True) != vault or not vault.is_dir():
        raise ValueError("Vault identity changed")
    revision = state.get("integration", {}).get("commit", state["base"])
    verified = [r for r in state.get("verification", []) if r["revision"] == revision and r["passed"]]
    record = {
        "task": state["id"], "objective": state["objective"], "status": state["status"],
        "baseline": state["base"], "git_revision": revision,
        "decisions": state["route"], "files": state["files"],
        "graph": [{k: n[k] for k in ("id", "objective", "depends_on", "status")} for n in state["nodes"].values()],
        "verified_commands": [{"argv": r["argv"], "log_sha256": r["sha256"]} for r in verified],
        "unsuccessful_attempts": [{k: a.get(k) for k in ("provider", "model", "failure", "prompt_sha256")}
                                  for a in state["attempts"] if a["status"] in {"blocked", "failed", "lost"}],
        "unverified_findings": [item for n in state["nodes"].values() for item in n.get("handoff", {}).get("findings", [])],
        "open_questions": [b for n in state["nodes"].values() for b in n.get("handoff", {}).get("blockers", [])],
    }
    text = ("---\nkind: fusion-task\ngit_revision: " + revision + "\n---\n# Fusion task " + state["id"]
            + "\n\n```json\n" + json.dumps(record, ensure_ascii=True, indent=2) + "\n```\n")
    raw = text.encode()
    if len(raw) > 64_000 or SECRET.search(text):
        raise ValueError("Task note exceeds limits or contains credential-like text")
    digest = hashlib.sha256(raw).hexdigest()
    relative = f"Fusion-{state['id']}-{digest[:16]}.md"
    dest = vault / relative
    with tempfile.NamedTemporaryFile(dir=vault, prefix=".fusion-", delete=False) as pending:
        temp = Path(pending.name)
        try:
            pending.write(raw)
            pending.flush()
            os.fsync(pending.fileno())
            try:
                os.link(temp, dest)
            except FileExistsError:
                if dest.is_symlink() or not dest.is_file() or dest.stat().st_size != len(raw) or dest.read_bytes() != raw:
                    raise ValueError("Task note collision or user edit")
        finally:
            temp.unlink(missing_ok=True)
    return {"path": relative, "sha256": digest, "revision": revision}
