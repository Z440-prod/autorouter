"""Deterministic work done before (or instead of) frontier inference, and checkpoint recovery.

Nothing here calls a frontier model: constraint detection, toolchain preflight, read-only diagnostics,
orchestration compatibility and the recovery actions shown for a stopped task.
"""
from pathlib import Path
import re

from . import fusion_toolchain
from .fusion_agent import MAIN, clip
from .fusion_git import git
from .fusion_workspace import uncommitted
from .providers import ProviderError

# Bumped whenever a checkpoint can no longer be resumed with the strategy it was created with.
ORCHESTRATION = 2

# Only an unqualified prohibition counts: "do not modify AutoRouter itself" or "... files outside src" do not.
PROHIBITS = re.compile(
    r"\b(?:do not|don't|never|must not|without)\s+(?:modify|modifying|change|changing|edit|editing|alter|altering|"
    r"touch|touching|write|writing)\s+(?:to\s+)?(?:any\s+|the\s+|existing\s+)?(?:source(?:\s+code|\s+files)?|"
    r"code(?:base)?|files|repository|anything)(?=\s*(?:[.;,!\n)]|$|\band\b|\bor\b))"
    r"|\bread[- ]only (?:task|diagnostic|investigation|analysis|run|mode)\b|\bno (?:source|code) changes\b", re.I)
MECHANICAL = re.compile(r"\b(?:tests?|toolchains?|git status|dependenc\w*)\b", re.I)
JUDGEMENT = re.compile(r"\b(?:explain|review|analy[sz]\w*|why|architect\w*|design|audit|recommend\w*|propose|"
                       r"plan|root cause|summari[sz]e)\b", re.I)
WRITING_ROLES = {"implementation", "debugging"}


def intent(objective, *, read_only=False, diagnostic="auto", shaped=False):
    """(read_only, diagnostic). A diagnostic is answered by tools alone: no frontier call at all."""
    read_only = bool(read_only or diagnostic == "on" or PROHIBITS.search(objective))
    wanted = diagnostic == "on" or (diagnostic == "auto" and read_only and bool(MECHANICAL.search(objective))
                                    and not JUDGEMENT.search(objective))
    return read_only, wanted and bool(objective) and not shaped


def asks_for_claude(objective):
    return bool(re.search(r"\bclaude\b", objective, re.I)
                and not re.search(r"\b(?:without|no|not use|don't use)\s+claude\b", objective, re.I))


# ---- toolchains ---------------------------------------------------------------------------------
def repositories(root, state):
    return {MAIN: Path(root), **{name: Path(item["path"]) for name, item in state.get("repos", {}).items()}}


def require_toolchains(root, state, *, every_kind):
    """Refuse to start when a repository plainly needs a toolchain that nobody authorized.

    every_kind: diagnostics need each detected kind; other tasks only need something to have been chosen."""
    specifications = state.get("toolchains") or {}
    for name, path in repositories(root, state).items():
        specs = specifications.get(name) or specifications.get(MAIN) or []
        if "none" in specs:
            continue
        suggested = fusion_toolchain.discover(path)
        if specs:
            labels = fusion_toolchain.resolve(specs).labels
            have = {"rust" if x.startswith("rust ") else "python" if x.startswith("python venv") else "dir"
                    for x in labels}
            missing = [s for s in suggested if ("rust" if s.startswith("rust") else "python") not in have
                       and "dir" not in have] if every_kind else []
        else:
            missing = suggested
        if missing:
            every = " ".join(suggested)
            raise ProviderError(
                f"Missing toolchain for repository {name}: it needs {', '.join(missing)} and none is authorized. "
                f"No provider was called. Authorize it with `/toolchain {name} {every}` "
                f"(CLI: `autorouter fusion-workspace toolchain {name} {every}`), then resume; "
                f"use `none` instead to run with system tools only.")


def test_commands(bench, name):
    """Test commands that the committed files and the authorized toolchain support."""
    paths = bench.paths(name)
    toolchain = bench.toolchain(name) or fusion_toolchain.Toolchain()
    commands = []
    if any(p.startswith("tests/") and p.endswith(".py") for p in paths):
        if any((Path(folder) / "pytest").is_file() for folder in toolchain.bins):
            commands.append(["pytest", "-q", "-p", "no:cacheprovider"])
        else:
            commands.append(["python3", "-m", "unittest", "discover", "-s", "tests"])
    if "Cargo.toml" in paths and any(x.startswith("rust ") for x in toolchain.labels):
        commands.append(["cargo", "test", "--offline", "--workspace",
                         *(["--locked"] if "Cargo.lock" in paths else [])])
    return commands


def run(bench, argv, directory, seconds, name, log):
    result, output = bench.run(argv, seconds, directory / log, repo=name)
    return {"repository": name, "argv": argv, "exit_code": result.exit_code, "passed": result.passed,
            "seconds": result.elapsed, "output": clip(output.decode(errors="replace"), 6000)}


def dependencies(bench, directory, seconds):
    """Cheap proof that the declared dependencies resolve offline. Broken project code does not fail this."""
    checks = []
    for name in bench.repos:
        toolchain = bench.toolchain(name)
        if not toolchain:
            continue
        paths = bench.paths(name)
        probes = []
        if any(x.startswith("python venv") for x in toolchain.labels):
            declared = "".join(bench.text(name, p) for p in ("pyproject.toml", "pytest.ini", "tox.ini") if p in paths)
            probes.append(["python", "-c", "import pytest" if "pytest" in declared else "import sys"])
        if "Cargo.toml" in paths and any(x.startswith("rust ") for x in toolchain.labels):
            probes.append(["cargo", "metadata", "--offline", "--format-version", "1",
                           *(["--locked"] if "Cargo.lock" in paths else [])])
        for index, argv in enumerate(probes):
            check = run(bench, argv, directory, seconds, name, f"preflight-{name}-{index}.log")
            if check["passed"]:
                check["output"] = ""
            checks.append(check)
    return checks


def require_dependencies(checks):
    failed = [c for c in checks if not c["passed"]]
    if failed:
        first = failed[0]
        raise ProviderError(
            f"Missing dependencies in repository {first['repository']}: `{' '.join(first['argv'])}` exited "
            f"{first['exit_code']} in the sandbox. No frontier provider was called. Install them outside the sandbox "
            f"(it has no network) or change /toolchain, then resume. Output: {first['output'][-600:]}")


# ---- read-only diagnostic -------------------------------------------------------------------------
def diagnose(root, state, bench, directory, seconds, notify=lambda text: None):
    """Revision, Git status, checkpoint documents, toolchains and real test runs."""
    report = {"repositories": {}, "commands": [], "blockers": []}
    for name, path in repositories(root, state).items():
        project = bench.repos[name]
        toolchain = bench.toolchain(name) or fusion_toolchain.Toolchain()
        paths = bench.paths(name)
        documents = sorted((p for p in paths if p.lower().endswith(".md") and re.search(
            r"todo|roadmap|changelog|checkpoint|status|report|phase|plan", p, re.I)),
            key=lambda p: (p.count("/"), p))
        head = {}
        for doc in documents[:2]:
            try:
                head[doc] = clip(bench.text(name, doc), 600)
            except (ValueError, UnicodeError):
                continue
        report["repositories"][name] = {
            "path": str(path), "revision": git(path, "rev-parse", "HEAD").stdout.decode().strip(),
            "tested_revision": project.revision, "uncommitted": uncommitted(path)[:40],
            "recent_commits": git(project.root, "log", "-5", "--format=%h %ad %s", "--date=short",
                                  project.revision).stdout.decode(errors="replace").splitlines(),
            "toolchains": toolchain.labels,
            "manifests": [p for p in ("pyproject.toml", "requirements.lock", "requirements.txt", "Cargo.toml",
                                      "Cargo.lock", "package.json", "go.mod") if p in paths],
            "documents": documents[:12], "document_excerpts": head,
        }
    given = [*((MAIN, c) for c in state["verify"]),
             *((n, c) for n, items in state.get("verify_repos", {}).items() for c in items)]
    commands = given or [(n, c) for n in bench.repos for c in test_commands(bench, n)]
    for index, (name, argv) in enumerate(commands):
        notify(f"run {name}: {' '.join(argv)}")
        check = run(bench, argv, directory, seconds(), name, f"verify-{index}-0.log")
        report["commands"].append(check)
        if check["exit_code"] in {124, 126, 127}:
            report["blockers"].append(f"{name}: `{' '.join(argv)}` could not complete (exit {check['exit_code']})")
    if not commands:
        report["blockers"].append("No test command was detected; add one with /check REPO COMMAND")
    if bench.withheld:
        report["withheld_files"] = sorted(bench.withheld)[:20]
    return report


def render(report):
    lines = ["Read-only diagnostic (deterministic tools; source not modified)."]
    for name, item in report["repositories"].items():
        lines.append(f"[{name}] HEAD {item['revision'][:12]}, tested {item['tested_revision'][:12]}, "
                     f"{len(item['uncommitted'])} uncommitted path(s); toolchains: "
                     f"{', '.join(item['toolchains']) or 'system only'}; manifests: {', '.join(item['manifests']) or 'none'}")
        lines += [f"  commit {c}" for c in item["recent_commits"][:3]]
        if item["documents"]:
            lines.append("  checkpoint documents: " + ", ".join(item["documents"][:6]))
    for check in report["commands"]:
        tail = [x for x in check["output"].splitlines() if x.strip()]
        summary = next((x for x in reversed(tail) if re.search(r"passed|failed|test result|Ran \d+|error", x)),
                       tail[-1] if tail else "")
        cargo = re.findall(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", check["output"])
        if cargo:  # one line per test binary: report the totals, not the last (often empty) one
            totals = [sum(int(row[i]) for row in cargo) for i in range(3)]
            summary = f"{totals[0]} passed, {totals[1]} failed, {totals[2]} ignored in {len(cargo)} test binaries"
        lines.append(f"{'PASS' if check['passed'] else 'FAIL'} [{check['repository']}] {' '.join(check['argv'])} "
                     f"(exit {check['exit_code']}, {check['seconds']}s) {summary.strip()[:200]}")
    lines += ["BLOCKER " + b for b in report["blockers"]]
    return "\n".join(lines)


# ---- compatibility and recovery -------------------------------------------------------------------
def compatibility(state):
    """None for a current checkpoint, otherwise {reason, migrate}. migrate=False means restart only."""
    if state.get("orchestration") == ORCHESTRATION or state.get("status") in {"verified", "reported", "superseded"}:
        return None
    obsolete = None
    if (state.get("strategy") == "single" and not state.get("files") and not state.get("graph")
            and "agent_allowed" not in state):
        obsolete = "its one-shot strategy sends no repository context"
    elif state.get("strategy") == "agentic" and PROHIBITS.search(state.get("objective", "")):
        obsolete = "it planned an implementation phase for an objective that prohibits source changes"
    return {"reason": f"created by AutoRouter {state.get('harness', 'unknown')} with older orchestration"
                      + (f"; {obsolete}" if obsolete else ""), "migrate": obsolete is None}


def require_compatible(state, options):
    found = compatibility(state)
    if not found:
        return
    task = state["id"]
    if getattr(options, "migrate", False):
        if not found["migrate"]:
            raise ValueError(f"Task {task} cannot be migrated ({found['reason']}). Use `/restart {task}` "
                             f"(CLI: `autorouter run --resume {task} --restart`).")
        state["migrated_from"] = state.get("harness")
        state["orchestration"] = ORCHESTRATION
        state.setdefault("agent_allowed", False)  # keep exactly the strategy the checkpoint already has
        state.setdefault("repos", {})
        return
    choices = f"`/restart {task}` starts a fresh task with the same objective" + (
        f", or `/migrate {task}` keeps its checkpoint" if found["migrate"] else "")
    raise ValueError(f"Task {task} was not resumed: {found['reason']}. {choices} "
                     f"(CLI: `autorouter run --resume {task} --restart`{' or --migrate' if found['migrate'] else ''}).")


def recovery(state, used=0):
    """The next actions that can actually succeed for a stopped task."""
    task, status = state["id"], state.get("status")
    if status == "superseded":
        return [f"Restarted as {state.get('superseded_by')}"]
    if status not in {"paused", "failed"}:
        return []
    found = compatibility(state)
    if found:
        return [f"/restart {task}", *([f"/migrate {task}"] if found["migrate"] else [])]
    error, resume = state.get("error") or "", f"/resume {task}"
    low = error.lower()
    limits = state["limits"]
    if "context budget" in low:
        return [f"/limits context={limits['context_bytes'] * 2}", resume]
    if "budget" in low and (len(state.get("attempts", [])) >= limits.get("calls", 99)
                            or state.get("wall_seconds", 0) >= limits.get("seconds", float("inf"))):
        # Call and time limits have no terminal setting; a fresh task is the direct way out.
        return [f"/restart {task}", f"CLI: autorouter run --resume {task} --retry-incomplete --max-calls 16 "
                                    "--max-seconds 7200"]
    if "budget" in low:
        limit = state["limits"]["tokens"]
        return [f"/limits tokens={max(limit * 2 if used * 2 > limit else limit, used + 50_000)}", resume,
                f"/restart {task}"]
    if "missing toolchain" in low or "missing dependencies" in low:
        return ["/toolchain suggested", resume]
    if "claude" in low:
        return ["In the repository run `claude`, then /fusion-task", resume]
    if "head changed" in low:
        return [f"/restart {task}"]
    return [resume, f"/restart {task}"]


def contributions(state, claude_available=True):
    """Why each provider did or did not do work on this task."""
    result = {}
    for name in ("openai", "anthropic", "local"):
        attempts = [a for a in state["attempts"] if a["provider"] == name or
                    (name == "anthropic" and a["provider"] == "anthropic-native")]
        if attempts:
            result[name] = f"{len(attempts)} call(s): " + ", ".join(sorted({a["role"] for a in attempts}))
        elif name == "openai":
            result[name] = ("not called: deterministic diagnostic" if state.get("strategy") == "diagnostic"
                            else "not called")
        elif name == "anthropic":
            nodes = {k: n["status"] for k, n in state.get("nodes", {}).items() if n.get("kind") == "claude"}
            result[name] = (", ".join(f"{k} {v} (native session)" for k, v in nodes.items()) if nodes else
                            "idle: Claude Code is not installed" if not claude_available else
                            "idle: no Claude subtask requested (/agentic claude ROLE)")
        else:
            result[name] = state.get("local_note") or (
                state.get("task_profile", {}).get("assist", {}).get("classify")) or "idle: no running local model was used"
    return result
