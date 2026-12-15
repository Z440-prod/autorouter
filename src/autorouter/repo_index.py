"""Immutable per-commit repository index shared by the planner, MCP file retrieval and relevance ranking.

Built once per commit from committed content (never the working tree) and cached on disk, so a second task on
the same revision pays nothing. Pure software: symbols, imports and identifier sets, no model call.
"""
from collections import Counter
from functools import lru_cache
import json
import os
from pathlib import Path, PurePosixPath
import re

from .fusion_git import git
from .memory import has_secret
from .universal import workspace_dir

SUFFIX = {".py", ".rs", ".js", ".ts", ".tsx", ".jsx", ".go", ".c", ".h", ".cpp", ".java", ".sh", ".md", ".toml", ".json"}
SYMBOL = re.compile(r"^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:def|class|fn|struct|enum|trait|impl|function|interface|type|mod|func)\s+([A-Za-z_][A-Za-z0-9_]*)", re.M)
WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]{2,}")
STOP = {"the", "and", "for", "that", "with", "this", "from", "self", "def", "return", "import", "not", "are", "use", "pub", "let",
        "none", "true", "false", "str", "int", "class", "fn", "mut", "impl", "std", "new"}
VERSION = 4
MAX_FILES = 20_000  # beyond this the index records how many files it left out


PARTS = re.compile(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+")


@lru_cache(maxsize=200_000)
def split_word(word):
    """Search terms for one identifier: its camel/snake parts and itself. Cached: identifiers repeat heavily."""
    found = [p.lower() for p in PARTS.findall(word) if len(p) > 2]
    found.append(word.lower())
    return tuple(w for w in found if w not in STOP)


def words(text):
    return [term for w in WORD.findall(text) for term in split_word(w)]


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


def blobs(root, wanted, largest=400_000):
    """{path: bytes} for [(path, object id)] with two Git processes in total; oversized blobs are left out."""
    if not wanted:
        return {}
    ids = "".join(oid + "\n" for _, oid in wanted).encode()
    sizes = [line.split() for line in git(root, "cat-file", "--batch-check", data=ids).stdout.splitlines()]
    small = [item for item, size in zip(wanted, sizes) if len(size) == 3 and int(size[2]) <= largest]
    out, at = {}, 0
    if small:
        raw = git(root, "cat-file", "--batch", data="".join(oid + "\n" for _, oid in small).encode()).stdout
        for path, _ in small:
            end = raw.index(b"\n", at)
            size = int(raw[at:end].split()[2])
            out[path] = raw[end + 1:end + 1 + size]
            at = end + size + 2
    return out


def decode(raw):
    """Committed text for indexing only (not sent to a model); binary and credential-like content is withheld."""
    try:
        text = raw.decode()
    except UnicodeDecodeError:
        return None
    return None if "\x00" in text or has_secret(text) else text


def entry_for(path, text):
    freq = {}
    for word, count in Counter(WORD.findall(text)).items():  # first-seen order is preserved for stable ties
        for term in split_word(word):
            freq[term] = freq.get(term, 0) + count
    return {"bytes": len(text.encode()), "symbols": SYMBOL.findall(text)[:80], "imports": imports(path, text),
            "terms": dict(sorted(freq.items(), key=lambda kv: -kv[1])[:60])}


def build(project):
    candidates = [p for p in sorted(project.entries)
                  if PurePosixPath(p).suffix in SUFFIX and project.entries[p][0] in ("100644", "100755")]
    omitted = max(0, len(candidates) - MAX_FILES)
    candidates = candidates[:MAX_FILES]
    files = {}
    for start in range(0, len(candidates), 500):  # bounded memory
        batch = candidates[start:start + 500]
        for path, raw in blobs(project.root, [(p, project.entries[p][2]) for p in batch]).items():
            text = decode(raw)
            if text is not None:
                files[path] = entry_for(path, text)
    return {"version": VERSION, "revision": project.revision, "files": files, "omitted_files": omitted}


_loaded = {}  # the last parsed index; callers treat it as read-only


def load(root, project):
    cache = workspace_dir(Path(root)) / "index" / f"{project.revision}.json"
    try:
        stat = cache.stat()
        key = (str(cache), stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns)
        if _loaded.get("key") == key:
            return _loaded["data"]
    except OSError:
        key = None
    try:
        data = json.loads(cache.read_text())
        if data.get("version") == VERSION and data.get("revision") == project.revision:
            _loaded.update(key=key, data=data)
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
