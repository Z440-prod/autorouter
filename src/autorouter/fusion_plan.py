"""Deterministic task decomposition, parallelism decision, reasoning-effort policy and failure classification.

None of this calls a model: dependency structure comes from the committed import graph, so a plan costs zero
provider calls and zero tokens, where the previous implementation spent a planning call.
"""
from . import repo_index

ID = "part-{}"


def decompose(index, files):
    return repo_index.components(index, list(dict.fromkeys(files)))


def plan_tasks(groups, objective):
    """Graph nodes for independent groups. Node objectives are short; the full specification travels once as
    `parent_objective` (see Run.worker_prompt), so a large specification is not duplicated per node."""
    nodes = []
    for i, group in enumerate(groups, 1):
        names = ", ".join(group)
        brief = objective.strip().splitlines()[0][:120] if objective.strip() else "Complete the task"
        nodes.append({"id": ID.format(i), "objective": f"{brief} (your part: edit only {names}; "
                      f"the parent objective holds the full requirements)"[:880], "files": group, "depends_on": []})
    return {"tasks": nodes}


def parallel_decision(groups, providers, mode, profile, objective_bytes=0):
    """Parallel only when independent groups exist, a second capable provider exists and the saving is plausible."""
    if len(groups) < 2:
        return False, "files are import-coupled or a single group: one worker avoids coordination cost"
    if len(providers) < 2:
        return False, "only one automatic provider is available"
    if mode == "eco":
        return False, "eco never adds coordination calls"
    heavy = profile["difficulty"] != "low" or len(groups) >= 3 or objective_bytes > 20_000
    if mode == "auto" and not heavy:
        return False, "independent groups exist but the task is small; coordination would cost more than it saves"
    return True, f"{len(groups)} import-independent groups across {len(providers)} providers"


def effort_for(role, mode, profile, objective_bytes=0, prior_failures=0):
    """Target reasoning effort before clamping to what the model advertises."""
    if role == "repair":
        return "high"
    if mode == "deep" and role != "summary":
        return "medium" if prior_failures == 0 else "high"
    if role == "summary":
        return "minimal"
    if mode == "eco":
        return "low"
    big = objective_bytes > 20_000
    if role in {"implementation", "plan"} and (profile["difficulty"] == "high" or profile["risk"] == "high" or big):
        return "medium"
    if prior_failures:
        return "medium"
    return "low"


FAILURES = {
    "rate_limited": ("pause", False, "provider limit reached; checkpoint and resume after the reset"),
    "subscription_exhausted": ("pause", False, "included subscription usage is exhausted; resume after the reset"),
    "rate_limit": ("pause", False, "provider rate limit; checkpoint and resume after the reset"),
    "overloaded": ("back-off", True, "provider overloaded; bounded exponential back-off"),
    "authentication": ("operator", False, "sign in again with the provider's official client"),
    "model_unavailable": ("switch-model", False, "the model is not available to this account"),
    "context_exhausted": ("reduce-context", False, "the request exceeds the model context window"),
    "transport": ("retry-once", True, "network failure; retry once"),
    "process_exit": ("retry-once", True, "the provider process exited; retry once"),
    "cancelled": ("stop", False, "operator interrupted"),
    "timeout": ("retry-once", True, "retry once with the same context; a second timeout stops"),
    "invalid_output": ("retry-once", True, "one retry; an identical request is refused"),
    "missing_context": ("add-context", True, "supply the named file or request one bounded help review"),
    "insufficient_progress": ("escalate", False, "no useful edit; do not verify or repair, change provider or effort"),
    "unavailable": ("switch-provider", False, "provider unavailable; pick another authorized one"),
}


def classify_failure(kind=None, limited=False):
    key = (kind if kind in {"subscription_exhausted", "rate_limit"} else "rate_limited") if limited else (
        kind or "unavailable")
    action, retryable, note = FAILURES.get(key, FAILURES["unavailable"])
    return {"kind": key, "action": action, "retryable": retryable, "note": note}
