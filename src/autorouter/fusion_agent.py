"""Agentic repository access mediated by AutoRouter.

The provider never gets its own shell or filesystem. It calls these tools (App Server `dynamicTools`), and the
controller answers them from committed Git content plus an in-memory candidate overlay. Commands run in
Bubblewrap on a throwaway copy, without network, credentials or the user's checkout. Only write tools change
the candidate; nothing here touches a working tree or a ref.
"""
from dataclasses import replace
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from . import fusion_toolchain, integrity
from .fusion_git import SENSITIVE, Project, git, path_name, protected, ref, verify
from .fusion_workspace import uncommitted
from .hosts import atomic
from .memory import SECRET
from .routing import schema

MAIN = "main"
# Whole files are withheld from command copies only for actual secret material: a rule as broad as the output
# filter would drop ordinary code such as `secret = tmp_path / "x"` or a PEM-detection pattern.
MATERIAL = re.compile(
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----\s+[A-Za-z0-9+/=]{20,}|\bsk-[A-Za-z0-9_-]{16,}|\bgh[pousr]_[A-Za-z0-9]{30,}|"
    r"\bgithub_pat_[A-Za-z0-9_]{30,}|\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|"
    r"\beyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{16,}|"
    r"(?i:api[_-]?key|access[_-]?token|password|secret)[\"']?\s*[:=]\s*[\"'][^\"'\s]{12,}[\"']")
MAX_SOURCE = 400_000      # largest file the agent may read or rewrite
MAX_OUTPUT = 8_000        # characters returned by one tool call
NOTICE = re.compile(r"\[PARTIAL(?: line)?: \d+ of \d+ ")  # a truncation notice as it appears in tool output
GIT_METADATA = re.compile(r"(?:^|/)\.(?:gitignore|gitattributes|gitleaksignore|github)(?:/|$)")
MAX_TREE = 200_000_000    # bytes materialized for one command
SMALL_REPO = 12_000       # characters: a repository this small is sent whole, saving list/read round trips

STR = {"type": "string"}
LIST = {"type": "array", "items": STR}
PLAN_REPORT = schema({"summary": STR, "plan": LIST, "needs_changes": {"type": "boolean"}, "blockers": LIST})
RESULT = schema({"summary": STR, "findings": LIST, "blockers": LIST, "next_action": STR})


def repo_specs(items, primary):
    """Operator-authorized additional repositories: `--repo NAME=PATH`. Nothing adjacent is ever assumed."""
    repos = {}
    for item in items:
        name, sep, raw = item.partition("=")
        if not sep or not re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", name) or name == MAIN or name in repos:
            raise ValueError("Use --repo NAME=PATH with a unique lowercase name other than 'main'")
        path = Path(raw).expanduser().resolve()
        top = git(path, "rev-parse", "--show-toplevel").stdout.decode().strip() if path.is_dir() else ""
        if Path(top or "/nonexistent").resolve() != path or path == primary:
            raise ValueError(f"--repo {name} must be the root of a different Git repository")
        repos[name] = {"path": str(path), "base": ref(path)}
    if len(repos) > 4:
        raise ValueError("At most four additional repositories")
    return repos


def redact(text):
    if SECRET.search(text):
        text = "\n".join("[line withheld: credential-like content]" if SECRET.search(line) else line
                         for line in text.splitlines())
        if SECRET.search(text):
            return "[output withheld: credential-like content]"
    return text


def clip(text, limit=MAX_OUTPUT, directory=None):
    """Redact, then shorten only with an explicit notice (and an artifact when `directory` is given)."""
    return integrity.excerpt(redact(text), limit, directory)


def safe(path):
    try:
        path_name(path)
        return True
    except ValueError:
        return False


def tool_spec(name, description, props, required=()):
    return {"type": "function", "name": name, "description": description, "inputSchema": {
        "type": "object", "properties": props, "required": list(required), "additionalProperties": False}}


INT = {"type": "integer"}
REPO = {"type": "string", "description": "Authorized repository name; default main"}
SPECS = [
    tool_spec("list_files", "List committed and candidate files under an optional directory prefix.",
              {"repo": REPO, "prefix": STR}),
    tool_spec("search", "Case-insensitive literal text search. Separate alternatives with '|'. Returns path:line: text.",
              {"repo": REPO, "query": STR, "prefix": STR}, ["query"]),
    tool_spec("read_file", "Read a file, optionally from line `start` for `lines` lines.",
              {"repo": REPO, "path": STR, "start": INT, "lines": INT}, ["path"]),
    tool_spec("find_symbol", "Locate definitions by name, with the files that import their modules. Cheaper than reading.",
              {"repo": REPO, "name": STR}, ["name"]),
    tool_spec("git_history", "Recent commits (optionally for one path), or one commit's message and diff.",
              {"repo": REPO, "path": STR, "commit": STR}),
    tool_spec("run_command", "Run a system command (argv, no shell) in an isolated, offline copy of the candidate. "
              "The primary repository is the working directory /repo; others are /repos/NAME. Files the command "
              "writes are discarded.", {"repo": REPO, "argv": LIST, "timeout": INT}, ["argv"]),
    tool_spec("read_output", "Read the full text behind a [PARTIAL] notice, by its artifact id, from character `offset`.",
              {"id": STR, "offset": INT}, ["id"]),
    tool_spec("write_file", "Create or replace a whole file in the candidate.",
              {"repo": REPO, "path": STR, "content": STR}, ["path", "content"]),
    tool_spec("replace_in_file", "Replace one exact, unique occurrence of `old` with `new` in the candidate.",
              {"repo": REPO, "path": STR, "old": STR, "new": STR}, ["path", "old", "new"]),
    tool_spec("delete_file", "Delete a file from the candidate.", {"repo": REPO, "path": STR}, ["path"]),
]


class Workbench:
    specs = SPECS

    def __init__(self, repos, directory, *, writable=(), rules=(), max_calls=150, toolchains=None, paths=None,
                 persist=True):
        """repos: {name: Project}. writable: primary paths when the operator restricted them, else empty.

        toolchains: {repo: [specification]}. paths: {repo: operator's repository path} for editable installs."""
        self.repos, self.directory = repos, Path(directory)
        self.specifications = toolchains or {}
        self.origins = paths or {name: str(project.root) for name, project in repos.items()}
        self.persist, self.seen, self.pressure = persist, {}, lambda: 0.0
        self.withheld = set()
        self.writable, self.rules = set(writable), list(rules)
        self.max_calls, self.calls, self.read_only = max_calls, 0, False
        self.max_files, self.repeats = 60, {}
        self.output_limit = MAX_OUTPUT
        self.notify = lambda text: None
        self.exhausted = lambda: False
        self.store = self.directory / "agent-overlay.json"
        self.overlay = {name: {} for name in repos}
        if persist and self.store.is_file():
            for name, files in json.loads(self.store.read_text()).items():
                if name in self.overlay:
                    self.overlay[name] = files
        self.log = []

    # ---- content ------------------------------------------------------------------------------
    def project(self, name):
        if name not in self.repos:
            raise ValueError(f"Repository {name!r} is not authorized. Authorized: {', '.join(self.repos)}. "
                             "Report it as a blocker if the objective needs it.")
        return self.repos[name]

    def paths(self, name, prefix=""):
        project = self.project(name)
        names = {p for p, (mode, _, _) in project.entries.items() if mode in ("100644", "100755")}
        for path, text in self.overlay[name].items():
            names.add(path) if text is not None else names.discard(path)
        prefix = prefix.strip("/")
        return sorted(p for p in names if safe(p) and (not prefix or p == prefix or p.startswith(prefix + "/")))

    def blobs(self, project, paths):
        """Committed bytes for many paths with one Git process."""
        wanted = [(p, project.entries[p][2]) for p in paths]
        if not wanted:
            return {}
        raw = git(project.root, "cat-file", "--batch", data="".join(oid + "\n" for _, oid in wanted).encode()).stdout
        out, at = {}, 0
        for path, _ in wanted:
            end = raw.index(b"\n", at)
            size = int(raw[at:end].split()[2])
            out[path] = raw[end + 1:end + 1 + size]
            at = end + 2 + size
        return out

    def text(self, name, path):
        project = self.project(name)
        path_name(path)
        if path in self.overlay[name]:
            value = self.overlay[name][path]
        elif path in project.entries and project.entries[path][0] in ("100644", "100755"):
            raw = self.blobs(project, [path])[path]
            if len(raw) > MAX_SOURCE or b"\0" in raw:
                raise ValueError(f"{path} is binary or larger than {MAX_SOURCE} bytes")
            value = raw.decode(errors="strict")
            if SECRET.search(value):
                raise ValueError(f"{path} contains credential-like content and is withheld")
        else:
            value = None
        if value is None:
            raise ValueError(f"{path} does not exist in {name}")
        return value

    def materialize(self, destination, *, repository=False):
        """Write every repository's candidate beneath destination/NAME.

        Credential paths are omitted. Symlinks are recreated only when they stay inside the copy."""
        total = 0
        for name, project in self.repos.items():
            root = Path(destination) / name
            root.mkdir(parents=True)
            overlay = self.overlay[name]
            names, links = set(), set()
            for path, (mode, kind, _) in project.entries.items():
                if kind == "blob" and (not SENSITIVE.search(path) or GIT_METADATA.search(path)):
                    (links if mode == "120000" else names).add(path)
            for path, text in overlay.items():
                links.discard(path)
                names.add(path) if text is not None else names.discard(path)
            contents = self.blobs(project, sorted((names | links) - set(overlay)))
            contents.update({p: t.encode() for p, t in overlay.items() if t is not None})
            for path in sorted(names):
                raw = contents[path]
                # Committed credentials never reach a command: its output goes back to the provider.
                if MATERIAL.search(raw.decode(errors="ignore")):
                    self.withheld.add(f"{name}/{path}")
                    continue
                total += len(raw)
                if total > MAX_TREE:
                    raise ValueError("Repository is too large for an isolated command copy")
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(raw)
                if project.entries.get(path, ("",))[0] == "100755":
                    target.chmod(0o755)
            for path in sorted(links):
                destination_path = contents[path].decode(errors="replace")
                resolved = Path(os.path.normpath(root / path).rsplit("/", 1)[0]) / destination_path
                if destination_path.startswith("/") or not Path(os.path.normpath(resolved)).is_relative_to(root):
                    continue
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).symlink_to(destination_path)
            if repository:
                # Many suites ask Git about their own tree; give them a throwaway one-commit repository.
                git(root, "init", "-q", "--template=")
                git(root, "add", "-A", "-f")
                git(root, "commit", "-qm", "candidate", "--allow-empty")

    def toolchain(self, repo):
        specs = self.specifications.get(repo) or self.specifications.get(MAIN) or []
        if not specs:
            return None
        result = fusion_toolchain.resolve(specs)
        # An editable install points at the operator's checkout, which is not mounted: import the candidate instead.
        imports = []
        for source in result.sources:
            for name, origin in self.origins.items():
                if Path(source).is_relative_to(origin):
                    relative = Path(source).relative_to(origin).as_posix()
                    base = "/repo" if name == MAIN else "/repos/" + name
                    imports.append(base if relative == "." else f"{base}/{relative}")
        if imports:
            result.env["PYTHONPATH"] = ":".join(imports)
        return result

    def run(self, argv, timeout, log, *, repo=MAIN, guard=False):
        """Run one command in a fresh writable copy of the candidate; everything it writes is thrown away.

        With guard=True the command fails if it altered an existing acceptance file of its own copy."""
        self.project(repo)
        toolchain = self.toolchain(repo)
        with tempfile.TemporaryDirectory(prefix="autorouter-agent-") as temp:
            tree, build = Path(temp) / "tree", Path(temp) / "build"
            build.mkdir()
            self.materialize(tree, repository=toolchain is not None)
            watched = {}
            if guard:
                for name, project in self.repos.items():
                    for path in project.entries:
                        file = tree / name / path
                        rules = self.rules if name == MAIN else []
                        if protected(path, rules) and file.is_file() and not file.is_symlink():
                            watched[file] = file.read_bytes()
            mounts = [(tree / name, "/repos/" + name) for name in self.repos if name != MAIN]
            result = verify(argv, tree / repo, log, timeout, writable=True, mounts=mounts, toolchain=toolchain,
                            build=build)
            altered = [str(f.relative_to(tree)) for f, raw in watched.items()
                       if not f.is_file() or f.read_bytes() != raw]
            if altered:
                with log.open("ab") as stream:
                    stream.write(("\nAutoRouter: the command altered acceptance files: "
                                  + ", ".join(altered[:5]) + "\n").encode())
                result = replace(result, passed=False, exit_code=result.exit_code or 125)
            return result, log.read_bytes()

    def orientation(self):
        """A small map so exploration starts somewhere: no file contents."""
        result = {}
        for name, project in self.repos.items():
            names = self.paths(name)
            folders = {}
            for path in names:
                key = path.rsplit("/", 1)[0] + "/" if "/" in path else "./"
                folders[key] = folders.get(key, 0) + 1
            docs = [p for p in names if p.lower().endswith((".md", ".rst", ".txt"))]
            result[name] = {
                "toolchain": (self.toolchain(name) or fusion_toolchain.Toolchain()).labels,
                "tracked_files": len(names),
                "directories": dict(sorted(folders.items(), key=lambda kv: -kv[1])[:40]),
                "documents": sorted(docs, key=lambda p: (p.count("/"), p))[:40],
                "recent_commits": clip(git(project.root, "log", "-8", "--format=%h %s", project.revision)
                                       .stdout.decode(errors="replace"), 1200),
            }
        return result

    def small_sources(self):
        """{repo: {path: text}} when every authorized file together is tiny, else None. All or nothing, so the
        model can be told truthfully that it has the complete tracked content."""
        out, total = {}, 0
        for name, project in self.repos.items():
            names = self.paths(name)
            tracked = sum(mode in ("100644", "100755", "120000") for mode, _, _ in project.entries.values())
            if len(names) > 40 or len(names) < tracked:  # many files, or some are withheld
                return None
            out[name] = {}
            for path in names:
                try:
                    text = self.text(name, path)
                except (ValueError, UnicodeError):
                    return None
                total += len(text) + len(path)
                if total > SMALL_REPO:
                    return None
                out[name][path] = text
        return out

    # ---- tools --------------------------------------------------------------------------------
    def t_list_files(self, repo=MAIN, prefix=""):
        names = self.paths(repo, prefix)
        return "\n".join(names[:600]) + (f"\n[{len(names) - 600} more; narrow the prefix]" if len(names) > 600 else "")

    def t_search(self, query, repo=MAIN, prefix=""):
        needles = [q.lower() for q in query.split("|") if q.strip()]
        if not needles:
            raise ValueError("Empty query")
        project = self.project(repo)
        names = self.paths(repo, prefix)
        committed = [p for p in names if p not in self.overlay[repo]]
        hits, total, binary, cut = [], 0, [], 0
        for start in range(0, len(names), 1000):  # bounded memory, but every file is searched
            batch = names[start:start + 1000]
            wanted = set(committed) & set(batch)
            contents = self.blobs(project, [p for p in batch if p in wanted])
            for path in batch:
                value = self.overlay[repo].get(path)
                raw = value.encode() if value is not None else contents.get(path, b"")
                if b"\0" in raw:
                    binary.append(path)
                    continue
                text = raw.decode(errors="replace")
                lowered = text.lower()
                if not any(n in lowered for n in needles):
                    continue  # a line can only match if the file does
                for number, line in enumerate(text.splitlines(), 1):
                    if any(n in line.lower() for n in needles):
                        total += 1
                        if len(hits) < 80:
                            line = line.strip()
                            if len(line) > 200:
                                cut += 1
                                line = line[:200] + f" [PARTIAL line: 200 of {len(line)} characters shown; read_file to see it]"
                            hits.append(f"{path}:{number}: {line}")
        notes = []
        if total > len(hits):
            notes.append(f"[truncated: showing {len(hits)} of {total} matching lines; narrow the query or prefix]")
        entries = getattr(project, "entries", {})
        excluded = sum(1 for p, (mode, _, _) in entries.items() if mode in ("100644", "100755") and not safe(p)
                       and (not prefix or p.startswith(prefix.strip("/") + "/")))
        if excluded:
            notes.append(f"[not searched: {excluded} files withheld for sensitive or unsupported path names]")
        if binary:
            notes.append(f"[not searched: {len(binary)} binary files, for example {binary[0]}]")
        found = "\n".join(hits) or ("No matches in the searched text files" if binary or excluded else "No matches")
        return "\n".join([found, *notes])

    def t_find_symbol(self, name, repo=MAIN):
        from . import repo_index
        project = self.project(repo)
        data = repo_index.load(project.root, project)
        index = data["files"]
        needle = name.lower()
        found = [(path, symbol) for path, item in index.items() for symbol in item["symbols"]
                 if needle in symbol.lower() and safe(path)]
        extra, found = max(0, len(found) - 30), found[:30]
        if not found:
            return "No definition matches; try search"
        stems = {Path(path).stem for path, _ in found[:5]}
        users = [path for path, item in index.items()
                 if any(imported.rsplit(".", 1)[-1] in stems for imported in item["imports"])]
        rows = [f"{path}: {symbol}" for path, symbol in found]
        if data.get("omitted_files"):
            rows.append(f"[index incomplete: {data['omitted_files']} files not indexed; use search]")
        if extra:
            rows.append(f"[truncated: {extra} more definitions; search for the exact name]")
        if users:
            more = f" [truncated: {len(users) - 15} more importers]" if len(users) > 15 else ""
            rows.append("imported by: " + ", ".join(users[:15]) + more)
        return "\n".join(rows)

    def t_read_file(self, path, repo=MAIN, start=1, lines=400):
        content = self.text(repo, path)
        key, digest = (repo, path, start, lines), hash(content)
        if self.seen.get(key) == digest:
            # Once per range: a second request gets the text again, in case it left the model's context.
            del self.seen[key]
            return f"[unchanged since your earlier read of {path}; ask again only if you no longer have it]"
        self.seen[key] = digest
        rows = content.splitlines()
        start, lines = max(1, start), max(1, min(lines, 800))
        part = "\n".join(rows[start - 1:start - 1 + lines])
        if len(part) > MAX_OUTPUT and "\n" in part[:MAX_OUTPUT]:
            part = part[:MAX_OUTPUT].rsplit("\n", 1)[0]  # a single longer line is left to the PARTIAL notice
        elif len(part) > MAX_OUTPUT:
            part = part.split("\n", 1)[0]
        shown = part.count("\n") + 1
        more = f"\n[lines {start}-{start + shown - 1} of {len(rows)}]" if start + shown - 1 < len(rows) else ""
        return part + more

    def t_read_output(self, id, offset=0):
        text = integrity.load(self.directory, id)
        offset = max(0, int(offset))
        size = max(500, self.output_limit - 300)
        part = text[offset:offset + size]
        end = offset + len(part)
        rest = f"; next offset={end}" if end < len(text) else "; end"
        return part + f"\n[characters {offset}-{end} of {len(text)}{rest}]"

    def t_git_history(self, repo=MAIN, path="", commit=""):
        project = self.project(repo)
        if path:
            path_name(path)
        if commit:
            if not re.fullmatch(r"[0-9a-f]{4,64}", commit):
                raise ValueError("Give a hexadecimal commit ID")
            head = git(project.root, "show", "-s", "--format=%h %ad %s%n%n%b", "--date=short", commit).stdout
            files = git(project.root, "diff-tree", "--no-commit-id", "--name-only", "-r", "--root", "-z", commit).stdout
            names = [p for p in files.decode(errors="replace").split("\0") if p and safe(p) and (not path or p == path)]
            body = git(project.root, "show", "--format=", "--no-ext-diff", "--no-textconv", commit, "--",
                       *names).stdout if names else b""
            return (head + b"\n" + body).decode(errors="replace")
        return git(project.root, "log", "-30", "--format=%h %ad %s", "--date=short", project.revision, "--",
                   *([path] if path else [])).stdout.decode(errors="replace") or "No history"

    def t_run_command(self, argv, repo=MAIN, timeout=60):
        if not argv or not all(isinstance(a, str) for a in argv) or len(json.dumps(argv)) > 4000:
            raise ValueError("argv must be a short list of strings")
        ceiling = 900 if self.specifications else 180
        result, output = self.run(argv, max(1, min(timeout, ceiling)), self.directory / "agent-command.log", repo=repo)
        return f"exit {result.exit_code} in {result.elapsed}s\n" + output.decode(errors="replace")

    def authorize_write(self, repo, path):
        project = self.project(repo)
        if self.read_only:
            raise ValueError("This is the investigation phase; edits are accepted in the implementation phase")
        project.validate_path(path)
        # Rules apply to the primary repository; built-in verifier protection applies everywhere. New test files
        # are allowed (they cannot weaken an existing check); existing ones and operator verifiers are not.
        existing = path in project.entries
        named = any(path == r or path.startswith(r + "/") for r in self.rules) if repo == MAIN else False
        config = re.search(r"(?i)(?:^|/)(?:conftest\.py|pytest\.ini|tox\.ini|justfile|(?:gnu)?makefile|"
                           r"package(?:-lock)?\.json|pyproject\.toml|cargo\.toml|go\.mod|__init__\.py)$", path)
        if named or (protected(path, []) and (existing or config)):
            raise ValueError(f"{path} is protected by the acceptance criteria and cannot be changed")
        top = path.split("/")[0]
        taken = any(p == top or p.startswith(top + "/") for p in project.entries)
        if not taken and top.removesuffix(".py") in sys.stdlib_module_names | {"sitecustomize", "usercustomize",
                                                                            "pytest", "_pytest", "pluggy"}:
            raise ValueError(f"A new top-level {top} would shadow a module the verifier imports")
        if self.writable and (repo != MAIN or path not in self.writable):
            raise ValueError(f"The operator restricted edits to: {', '.join(sorted(self.writable))}")

    def put(self, repo, path, content):
        if content is not None and (len(content.encode()) > MAX_SOURCE or "\0" in content or SECRET.search(content)):
            raise ValueError("Content is oversized, binary or credential-like")
        if content is not None and NOTICE.search(content):
            before = self.overlay[repo].get(path)
            if before is None and path in self.repos[repo].entries:
                before = self.blobs(self.repos[repo], [path])[path].decode(errors="replace")
            if len(NOTICE.findall(content)) > len(NOTICE.findall(before or "")):
                raise ValueError(f"{path}: the content carries a PARTIAL notice from truncated tool output. "
                                 "Read the whole file before replacing it.")
        if content is None and path not in self.repos[repo].entries:
            self.overlay[repo].pop(path, None)
        elif content is not None and path in self.repos[repo].entries and path not in self.overlay[repo] \
                and self.blobs(self.repos[repo], [path])[path] == content.encode():
            return
        else:
            self.overlay[repo][path] = content
        if sum(len(files) for files in self.overlay.values()) > self.max_files:
            raise ValueError(f"Candidate exceeds {self.max_files} changed files")
        if self.persist:
            atomic(self.store, json.dumps(self.overlay).encode())  # persisted before the model is told it happened

    def t_write_file(self, path, content, repo=MAIN):
        self.authorize_write(repo, path)
        self.put(repo, path, content)
        return f"wrote {path} ({len(content)} characters)"

    def t_replace_in_file(self, path, old, new, repo=MAIN):
        self.authorize_write(repo, path)
        value = self.text(repo, path)
        if not old or value.count(old) != 1:
            raise ValueError(f"`old` must occur exactly once (found {value.count(old) if old else 0})")
        self.put(repo, path, value.replace(old, new, 1))
        return f"edited {path}"

    def t_delete_file(self, path, repo=MAIN):
        self.authorize_write(repo, path)
        self.text(repo, path)
        self.put(repo, path, None)
        return f"deleted {path}"

    def repetition(self, name, args, ok, text):
        """How often this exact call has produced this exact result since the candidate last changed."""
        if name in {"write_file", "replace_in_file", "delete_file"} and ok:
            self.repeats.clear()
            return 1
        key = integrity.digest(json.dumps([name, args, ok, re.sub(r"\d+(\.\d+)?s\b", "", text)], sort_keys=True,
                                          default=str))
        self.repeats[key] = self.repeats.get(key, 0) + 1
        return self.repeats[key]

    def call(self, name, args):
        """Returns (success, text). Errors go back to the model so that it can correct itself."""
        self.calls += 1
        args = args if isinstance(args, dict) else {}
        label = f"{name} {str(args.get('path') or args.get('query') or args.get('argv') or args.get('prefix') or '')[:120]}"
        self.notify(label)
        if max(self.repeats.values(), default=0) >= 8:
            ok, text = False, "Loop detected: the same call kept returning the same result. Return your final result now."
        elif self.calls > self.max_calls or self.exhausted():
            ok, text = False, "Tool budget exhausted. Stop calling tools and return your final result now."
        else:
            handler = getattr(self, "t_" + name, None) if name in {s["name"] for s in SPECS} else None
            try:
                if handler is None:
                    raise ValueError("Unknown tool")
                ok, text = True, clip(handler(**args), self.output_limit, self.directory)
            except (ValueError, TypeError, KeyError, OSError, RuntimeError, UnicodeError,
                    subprocess.SubprocessError) as error:
                ok, text = False, clip(str(error) or type(error).__name__, 600, self.directory)
        count = self.repetition(name, args, ok, text)
        if count >= 4:
            text += f"\n[This exact call has returned this result {count} times. Change approach.]"
        if ok and self.pressure() >= .8:
            text += "\n[AutoRouter: over 80% of the task's token budget is used. Finish now.]"
        self.log.append({"tool": name, "target": label[len(name) + 1:], "ok": ok, "chars": len(text)})
        with (self.directory / "agent-tools.jsonl").open("a") as stream:
            stream.write(json.dumps(self.log[-1]) + "\n")
        return ok, text

    def changed(self):
        return {name: sorted(files) for name, files in self.overlay.items() if files}


def open_workbench(root, state, directory):
    source = Path(state.get("source", root))
    repos = {MAIN: Project(source, state["base"])}
    origins = {MAIN: str(root)}
    if ref(root) != state.get("head", state["base"]):
        raise ValueError("Repository HEAD changed since the checkpoint")
    for name, item in state.get("repos", {}).items():
        if ref(Path(item["path"])) != item.get("head", item["base"]):
            raise ValueError(f"Repository {name} HEAD changed since the checkpoint")
        repos[name] = Project(Path(item.get("source", item["path"])), item["base"])
        origins[name] = item["path"]
    return Workbench(repos, directory, writable=state["files"], rules=state["protect"],
                     toolchains=state.get("toolchains"), paths=origins)
