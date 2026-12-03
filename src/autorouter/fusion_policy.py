"""Local routing policy and versioned, outcome-based estimates."""
from collections import Counter
import json
import math
from pathlib import PurePosixPath
import re
from statistics import median

from . import __version__
from .state import TaskStore


POLICY_VERSION = 2
PHASE = {"plan": "planning", "implementation": "implementation", "review": "review",
         "repair": "repair", "summary": "review", "verification": "verification"}
CATEGORIES = {
    "architecture": r"architect|design",
    "implementation": r"implement|feature|add",
    "bugfix": r"bug|fix|regression",
    "debugging": r"debug|diagnose|trace",
    "rust": r"rust|cargo|\.rs\b",
    "python": r"python|pytest|\.py\b",
    "frontend": r"frontend|react|css|tsx|ui",
    "backend": r"backend|database|api|server",
    "security": r"security|credential|authentication|authorization|permissions|sandbox",
    "performance": r"performance|latency|memory|profile|optimiz\w*",
    "documentation": r"documentation|readme|docs",
    "comprehension": r"understand|explain|comprehension",
    "ci": r"ci|cd|pipeline|workflow",
    "testing": r"tests?|testing|coverage|assert\w*",
    "research": r"research|evidence|benchmark",
    "infrastructure": r"infrastructure|terraform|kubernetes|deploy\w*",
    "refactoring": r"refactor\w*|restructure",
    "terminal": r"terminal|shell|cli",
}
RISK = {"security", "architecture", "infrastructure"}


def classify(objective, files):
    normalized = (objective + " " + " ".join(files)).lower()
    labels = [name for name, pattern in CATEGORIES.items() if re.search(r"\b(?:" + pattern + r")\b", normalized)]
    for suffix, category in ((".rs", "rust"), (".py", "python"), (".md", "documentation"),
                             (".tsx", "frontend"), (".css", "frontend")):
        if any(PurePosixPath(p).suffix == suffix for p in files) and category not in labels:
            labels.append(category)
    labels = sorted(labels or (["implementation"] if files else ["comprehension"]))
    risk = bool(RISK.intersection(labels))
    return {"labels": labels, "difficulty": "high" if risk or len(files) >= 5 else "medium" if len(files) > 1 else "low",
            "risk": "high" if risk else "ordinary"}


def load_policy(path):
    if path is None:
        return {}
    with path.open("rb") as stream:
        raw = stream.read(16_001)
    if len(raw) > 16_000:
        raise ValueError("Routing policy exceeds 16,000 bytes")
    data = json.loads(raw)
    if not isinstance(data, dict) or set(data) - {"phase_calls", "verification_seconds", "strategy_utility", "review_prior", "provider_prior", "phase_tokens"}:
        raise ValueError("Unknown routing policy field")
    for field in ("phase_calls", "phase_tokens", "strategy_utility", "review_prior", "provider_prior"):
        entries = data.get(field, {})
        if not isinstance(entries, dict):
            raise ValueError(f"{field} must be an object")
        for key, value in entries.items():
            if field.startswith("phase_"):
                if key not in set(PHASE.values()) - {"verification"} or type(value) is not int or not 0 <= value <= (16 if field == "phase_calls" else 200_000):
                    raise ValueError(f"Invalid phase budget {key}")
            elif type(value) not in (int, float) or not math.isfinite(value) or not -1 <= value <= 1:
                raise ValueError(f"Invalid {field} preference")
    seconds = data.get("verification_seconds", 450)
    if type(seconds) is not int or not 1 <= seconds <= 3600:
        raise ValueError("Invalid verification_seconds")
    return data


def phase_available(state, role, reservation, account):
    if state["limits"].get("unrestricted"):
        return True
    phase = PHASE[role]
    policy = state.get("policy", {})
    attempts = [a for a in state["attempts"] if PHASE.get(a["role"]) == phase]
    defaults = {"planning": 1, "review": 3, "repair": 1}
    calls = policy.get("phase_calls", {}).get(phase)
    counted = len(attempts)
    if calls is None:
        # Default phase call limits restart with each operator-authorized retry; otherwise one interrupted
        # attempt would block its phase forever. The task's total call and token limits still bound everything.
        calls = defaults.get(phase, state["limits"]["calls"])
        counted = sum(PHASE.get(a["role"]) == phase for a in state["attempts"][state.get("phase_epoch", 0):])
    tokens = policy.get("phase_tokens", {}).get(phase, state["limits"]["tokens"])
    return counted < calls and sum(account(a) for a in attempts) + reservation <= tokens


def select_strategy(mode, explicit, collaboration, files, graph, providers, task, policy, budget, groups=None, objective_bytes=0):
    if explicit:
        return explicit, {"source": "operator pin"}
    if graph:
        return ("parallel" if mode == "turbo" else "delegated"), {"source": "operator graph"}
    if collaboration and len(providers) >= 2:
        if not files:
            return "consensus", {"source": "operator collaboration"}
        if len(files) > 1:
            return ("parallel" if mode == "turbo" else "delegated"), {"source": "operator collaboration"}
    scores = {"single": {"success_prior": .75, "calls": 1, "latency_steps": 1.0, "coordination_risk": 0.0}}
    check = None
    if groups is not None:
        from .fusion_plan import parallel_decision
        allowed, check = parallel_decision(groups, providers, mode, task, objective_bytes)
    else:
        allowed = True
    if allowed and len(providers) >= 2 and files and len(files) > 1 and mode in {"auto", "turbo", "deep"}:
        scores["parallel"] = {"success_prior": .80 if mode == "turbo" else .75, "calls": 3,
                              "latency_steps": 1.7, "coordination_risk": .03}
    if len(providers) >= 2 and mode == "deep" and not files:
        scores["consensus"] = {"success_prior": .80 if task["risk"] == "high" else .75, "calls": 2,
                               "latency_steps": 1.0, "coordination_risk": .02}
    for name, row in scores.items():
        row["allowance"] = None
        row["cost"] = None
        row["token_reservation"] = row["calls"] * budget["output"]
        row["utility"] = round(row["success_prior"] - .035 * (row["calls"] - 1)
                               - .02 * (row["latency_steps"] - 1) - row["coordination_risk"]
                               + policy.get("strategy_utility", {}).get(name, 0), 4)
    viable = [name for name, row in scores.items()
              if row["calls"] <= budget["calls"] and row["token_reservation"] <= budget["tokens"]]
    return (max(viable, key=lambda n: scores[n]["utility"]) if viable else "single"), {
        "source": "deterministic expected utility", "hypotheses": scores,
        **({"parallel_check": check} if check else {})}


def reviewer_choice(state, available):
    requested = state.get("review_policy", "off")
    writer = state["lead"]
    if requested == "off":
        return None
    if requested == "same":
        return writer if writer in available else None
    if requested != "auto":
        return requested if requested in available else None
    if state["task_profile"]["risk"] != "high" or state["mode"] == "eco":
        return None
    candidates = [p for p in available if p != writer and p != "mock"]
    overrides = state.get("policy", {}).get("review_prior", {})
    return max(candidates, key=lambda p: overrides.get(f"{writer}>{p}", .025 if (writer, p) == ("openai", "anthropic") else 0),
               default=None)


class FusionStore(TaskStore):
    def __init__(self, path):
        super().__init__(path)
        self.db.executescript("""
            CREATE TABLE IF NOT EXISTS fusion_outcomes(
                policy INTEGER, harness TEXT, category TEXT, difficulty TEXT, strategy TEXT,
                task TEXT, generation INTEGER, transport TEXT, provider TEXT, model TEXT,
                effort TEXT, role TEXT, recorded REAL, data TEXT,
                PRIMARY KEY(task, generation)
            );
            CREATE INDEX IF NOT EXISTS fusion_route_outcomes
            ON fusion_outcomes(policy,harness,category,difficulty,strategy,transport,provider,role,recorded);
        """)

    def record_outcome(self, s, kind):
        if kind != "finished" or s.get("policy_version") != POLICY_VERSION:
            return
        profile = s["task_profile"]
        for a in s["attempts"]:
            self.db.execute(
                "INSERT OR REPLACE INTO fusion_outcomes VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (POLICY_VERSION, s["harness"], ",".join(profile["labels"]), profile["difficulty"],
                 s["strategy"], s["id"], a["generation"], a.get("transport", s["transport"]),
                 a["provider"], a["model"], a["effort"], a["role"], s["updated"], json.dumps({
                     **a, "verdict": s["status"], "review": s.get("review", {}).get("status"),
                     "tracked_files": s["route"]["tracked_files"], "revision": s["base"],
                 })),
            )

    def route_history(self, profile, strategy, transport, provider, role):
        cursor = self.db.execute(
            """SELECT data FROM fusion_outcomes WHERE policy=? AND harness=? AND category=?
               AND difficulty=? AND strategy=? AND transport=? AND provider=? AND role=?
               AND recorded >= strftime('%s','now','-90 days') + 0 ORDER BY recorded DESC LIMIT 40""",
            (POLICY_VERSION, __version__, ",".join(profile["labels"]), profile["difficulty"],
             strategy, transport, provider, role),
        )
        return [json.loads(row[0]) for row in cursor]


def measured_preference(history, choices, default):
    eligible = set(choices)
    counts, passes, sizes = Counter(), Counter(), {}
    tasks = set()
    for attempt in history:
        choice = (attempt["model"], attempt["effort"])
        identity = (attempt["node"], attempt.get("task_id"), attempt.get("prompt_sha256"), choice)
        if choice not in eligible or type(attempt.get("verified")) is not bool or identity in tasks:
            continue
        tasks.add(identity)
        counts[choice] += 1
        passes[choice] += attempt["verified"]
        usage = attempt.get("usage", {})
        if all(type(usage.get(k)) is int for k in ("input", "output")):
            sizes.setdefault(choice, []).append(usage["input"] + usage["output"])
    if counts[default] < 8:
        return default
    def score(choice):
        return (3 + passes[choice]) / (4 + counts[choice])
    cheaper = [c for c in eligible if counts[c] >= 8 and len(sizes.get(c, ())) >= 8
               and len(sizes.get(default, ())) >= 8 and score(c) >= score(default) - .025
               and median(sizes[c]) <= .9 * median(sizes[default])]
    return min(cheaper, key=lambda c: (median(sizes[c]), str(c)), default=default)
