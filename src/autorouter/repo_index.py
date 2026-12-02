"""Immutable per-commit repository index shared by the planner, MCP file retrieval and relevance ranking.

Built once per commit from committed content (never the working tree) and cached on disk, so a second task on
the same revision pays nothing. Pure software: symbols, imports and identifier sets, no model call.
"""
import json
import os
from pathlib import Path, PurePosixPath
import re

from .fusion_git import git
from .memory import SECRET
from .universal import workspace_dir

SUFFIX = {".py", ".rs", ".js", ".ts", ".tsx", ".jsx", ".go", ".c", ".h", ".cpp", ".java", ".sh", ".md", ".toml", ".json"}
SYMBOL = re.compile(r"^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:def|class|fn|struct|enum|trait|impl|function|interface|type|mod|func)\s+([A-Za-z_][A-Za-z0-9_]*)", re.M)
WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]{2,}")
STOP = {"the", "and", "for", "that", "with", "this", "from", "self", "def", "return", "import", "not", "are", "use", "pub", "let",
        "none", "true", "false", "str", "int", "class", "fn", "mut", "impl", "std", "new"}
VERSION = 3


def words(text):
    out = []
    for w in WORD.findall(text):
        out.extend(p.lower() for p in re.findall(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+", w) if len(p) > 2)
        out.append(w.lower())
    return [w for w in out if w not in STOP]


def imports(path, text):
    suffix = PurePosixPath(path).suffix
    found = set()
    if suffix == ".py":
        for m in re.finditer(r"^\s*(?:from\s+([.\w]+)\s+import\s+([\w, *]+)|import\s+([\w., ]+))", text, re.M):
            if m.group(1):
                found.add(m.group(1).lstrip("."))
                found.update(f"{m.group(1).lstrip('.')}.{x.strip()}".strip(".") for x in m.group(2).split(","))
            else:
                found.update(x.strip().split(" as ")[0] for x in m.group(3).split(","))
    elif suffix == ".rs":
        found.update(re.findall(r"^\s*(?:pub\s+)?mod\s+(\w+)\s*;", text, re.M))
        found.update(m.split("::")[0] for m in re.findall(r"use\s+(?:crate|super|self)::([\w:]+)", text))
    elif suffix in {".js", ".ts", ".tsx", ".jsx"}:
        found.update(re.findall(r"(?:from|require\()\s*['\"](\.[^'\"]+)['\"]", text))
    return sorted(x for x in found if x)


def read(project, path):
    """Committed blob for indexing only (not sent to a model): larger cap than prompt context, secrets withheld."""
    entry = project.entries.get(path)
    if not entry or entry[0] not in ("100644", "100755"):
        return None
    if int(git(project.root, "cat-file", "-s", entry[2]).stdout) > 400_000:
        return None
    try:
        text = git(project.root, "cat-file", "blob", entry[2]).stdout.decode()
    except UnicodeDecodeError:
        return None
    return None if "\x00" in text or SECRET.search(text) else text


def build(project):
    files = {}
    for path in sorted(project.entries)[:3000]:
        if PurePosixPath(path).suffix not in SUFFIX:
            continue
        text = read(project, path)
        if text is None:
            continue
        freq = {}
        for w in words(text):
            freq[w] = freq.get(w, 0) + 1
        files[path] = {"bytes": len(text.encode()), "symbols": SYMBOL.findall(text)[:80], "imports": imports(path, text),
                       "terms": dict(sorted(freq.items(), key=lambda kv: -kv[1])[:60])}
    return {"version": VERSION, "revision": project.revision, "files": files}


def load(root, project):
    cache = workspace_dir(Path(root)) / "index" / f"{project.revision}.json"
    try:
        data = json.loads(cache.read_text())
        if data.get("version") == VERSION and data.get("revision") == project.revision:
            return data
    except (OSError, ValueError):
        pass
    data = build(project)
    cache.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
    tmp = cache.with_suffix(f".{os.getpid()}.tmp")
    tmp.write_text(json.dumps(data))
    os.replace(tmp, cache)
    return data


def resolve(index, importer, target):
    """Map an import string to a tracked file, or None for third-party/standard-library names."""
    files = index["files"]
    here = PurePosixPath(importer).parent
    rel = target.replace(".", "/") if not target.startswith(".") else target
    for cand in (f"{rel}.py", f"{rel}/__init__.py", f"{rel}.rs", f"{rel}/mod.rs", f"src/{rel}.rs", f"src/{rel}.py",
                 *(f"{rel}{s}" for s in (".js", ".ts", ".tsx", ".jsx"))):
        for base in (PurePosixPath(""), here, PurePosixPath("src"), PurePosixPath("src") / here.name):
            p = (base / cand).as_posix().lstrip("./") if str(base) not in ("", ".") else cand
            p = os.path.normpath(p).replace(os.sep, "/")
            if p in files and p != importer:
                return p
    # dotted package prefixes: pkg.module.symbol -> pkg/module.py
    parts = target.split(".")
    while len(parts) > 1:
        parts.pop()
        r = resolve(index, importer, ".".join(parts)) if len(parts) else None
        if r:
            return r
    return None


def edges(index, names):
    names = set(names)
    out = set()
    for path in names:
        for target in index["files"].get(path, {}).get("imports", []):
            hit = resolve(index, path, target)
            if hit in names and hit != path:
                out.add(tuple(sorted((path, hit))))
    return sorted(out)


def components(index, names):
    """Connected groups of files linked by imports; independent groups can be edited concurrently."""
    parent = {n: n for n in names}

    def find(x):
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x
    for a, b in edges(index, names):
        parent[find(a)] = find(b)
    groups = {}
    for n in names:
        groups.setdefault(find(n), []).append(n)
    return sorted((sorted(g) for g in groups.values()), key=lambda g: g[0])


def rank(index, query, limit=8):
    """Deterministic relevance: path words, symbol names and identifier overlap, normalised by file size."""
    q = set(words(query))
    scored = []
    for path, info in index["files"].items():
        score = 3 * len(q & set(words(path.replace("/", " ")))) + 2 * len(q & {s.lower() for s in info["symbols"]})
        score += sum(min(c, 5) for w, c in info["terms"].items() if w in q) / 5
        if score > 0:
            scored.append((round(score, 3), path))
    return [(p, s) for s, p in sorted(scored, key=lambda t: (-t[0], t[1]))[:limit]]
