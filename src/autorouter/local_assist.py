"""Bounded local-model assistance, enabled only where measurement showed an advantage.

Policy (docs/evidence/qwen-v51-roles.json, 20/12/12/7/5 hand-labelled cases, Qwen3.5-2B Q8_0 on Vulkan):
  classify   deterministic 12/20 -> Qwen 17/20   ENABLED (additive label only)
  relevance  deterministic  7/12 -> Qwen 11/12   not wired in: on 20 repository queries re-ranking left hit@4 at
             11/20 (docs/evidence/qwen-v52-matched.json), so it cannot change which files are sent
  extract    deterministic 11/12 -> Qwen 12/12   disabled (1 case is not a measurable advantage; regex is free and exact)
  action     deterministic table is the specification -> Qwen 3/7   disabled
  edit       Qwen 3/5 verified single-file fixes  not routed automatically (offered only as an explicit local delegation)
Only an already-running server is used; nothing is started or downloaded for assistance, and any failure
falls back to the deterministic result. Output is schema-constrained and validated against closed sets."""
import json

from . import local_service
from .fusion_policy import CATEGORIES

POLICY = {"classify": True, "relevance": False, "extract": False, "action": False, "edit": False}


def ask(schema, system, user, max_tokens=24, timeout=20):
    cfg = local_service.settings()
    if not local_service.healthy(cfg["port"], timeout=0.5):
        return None
    body = json.dumps({"model": "q", "messages": [{"role": "system", "content": system}, {"role": "user", "content": user[:6000]}],
                       "temperature": 0, "max_tokens": max_tokens, "chat_template_kwargs": {"enable_thinking": False},
                       "response_format": {"type": "json_schema", "json_schema": {"name": "r", "schema": schema, "strict": True}}}).encode()
    try:
        from urllib.request import Request, urlopen  # first use only; see providers.request
        with urlopen(Request(f"http://127.0.0.1:{cfg['port']}/v1/chat/completions", body, {"Content-Type": "application/json"}), timeout=timeout) as r:
            return json.loads(json.load(r)["choices"][0]["message"]["content"])
    except (OSError, ValueError, KeyError, IndexError):
        return None


def refine_labels(objective, files, labels):
    """Add at most one model-suggested category. Never removes labels, so deterministic risk handling is unchanged."""
    if not POLICY["classify"]:
        return labels, None
    cats = sorted(CATEGORIES)
    r = ask({"type": "object", "properties": {"category": {"enum": cats}}, "required": ["category"]},
            "Classify the engineering task into exactly one category. Categories: " + ", ".join(cats), objective)
    if not r or r.get("category") not in CATEGORIES:
        return labels, None
    return sorted(set(labels) | {r["category"]}), r["category"]


def pick_relevant(query, candidates):
    """candidates: {path: symbols}. Returns one of the given paths or None."""
    if not POLICY["relevance"] or len(candidates) < 2:
        return None
    listing = "\n".join(f"{p}: {', '.join(s[:8]) or '(no symbols)'}" for p, s in candidates.items())
    r = ask({"type": "object", "properties": {"path": {"enum": list(candidates)}}, "required": ["path"]},
            "Pick the single file most relevant to the query.", f"Query: {query}\nFiles:\n{listing}")
    return r["path"] if r and r.get("path") in candidates else None
