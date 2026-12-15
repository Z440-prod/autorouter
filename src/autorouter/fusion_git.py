"""Isolated Git staging and operator-owned verification for managed changes."""

from dataclasses import dataclass
import hashlib
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import signal
import subprocess
import time

from .memory import SECRET
from .providers import child_env


MAX_FILE = 48_000
MAX_PATCH = 512_000
SENSITIVE = re.compile(
    r"(?i)(?:^|/)(?:\.(?:env(?:\.[^/]+)?|git[^/]*|ssh|aws|config|codex|claude|"
    r"netrc|npmrc|pypirc|docker|kube|gnupg|hg|svn)|"
    r"credentials?|secrets?|id_rsa|id_ed25519|auth\.json)(?:/|$)|\.(?:pem|p12|pfx|key)$"
)
PROTECTED = re.compile(
    r"(?i)(?:^|/)(?:tests?|specs?|__tests__|fixtures)(?:/|$)|"
    r"(?:^|/)(?:conftest\.py|pytest\.ini|tox\.ini|justfile|(?:gnu)?makefile|"
    r"package(?:-lock)?\.json|pyproject\.toml|cargo\.toml|go\.mod|"
    r"test_[^/]+|[^/]+(?:[._](?:test|spec))(?:\.[^/]+)?)(?:/|$)"
)


def path_name(value):
    if (not isinstance(value, str) or not re.fullmatch(r"[a-zA-Z0-9_@.+ -][a-zA-Z0-9_@.+ /-]{0,239}", value)
            or any(part in ("", ".", "..") or part.casefold() == ".git" for part in value.split("/"))
            or value.startswith("-") or SENSITIVE.search(value)):
        raise ValueError("Invalid or sensitive repository path")
    return value


def protected(path, rules):
    return PROTECTED.search(path) or any(path == rule or path.startswith(rule + "/") for rule in rules)


def scope_conflict(path, other):
    return path == other or path.startswith(other + "/") or other.startswith(path + "/")


def protect_verifiers(project, files, commands, protected_paths):
    rules = set(protected_paths)
    for argv in commands:
        for index, arg in enumerate(argv[1:], 1):
            # Handle ordinary script paths, unittest modules and pytest node IDs.
            name = arg.split("::", 1)[0].removeprefix("/repo/")
            name = os.path.normpath(name)
            if name in project.entries or name in files or any(p.startswith(name + "/") for p in files):
                rules.add(name)
            if argv[index - 1] == "-m":
                parts = arg.split(".")
                for end in range(1, len(parts) + 1):
                    module = "/".join(parts[:end])
                    for candidate in (module + ".py", module + "/__main__.py", module + "/__init__.py"):
                        if candidate in project.entries or candidate in files:
                            rules.add(candidate)
    if any(protected(p, rules) for p in files):
        raise ValueError("A writable path is protected by the acceptance criteria")
    for index, name in enumerate(files):
        if any(scope_conflict(name, other) for other in files[index + 1:]):
            raise ValueError("Writable files have overlapping path ownership")
    return sorted(rules)


def git(where, *args, data=None, check=True):
    env = {**child_env(), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
           "GIT_TERMINAL_PROMPT": "0", "GIT_NO_REPLACE_OBJECTS": "1",
           "GIT_ALLOW_PROTOCOL": "file", "GIT_NO_LAZY_FETCH": "1",
           "GIT_AUTHOR_NAME": "AutoRouter", "GIT_AUTHOR_EMAIL": "autorouter@localhost",
           "GIT_COMMITTER_NAME": "AutoRouter", "GIT_COMMITTER_EMAIL": "autorouter@localhost"}
    proc = subprocess.run(
        ["git", "-c", "core.hooksPath=" + os.devnull, "-c", "core.fsmonitor=false",
         "-c", "core.attributesFile=" + os.devnull, "--no-pager", "-C", str(where), *args],
        input=data, capture_output=True, env=env, timeout=30, check=False,
    )
    if check and proc.returncode:
        # Keep raw Git and file data out of terminal control sequences.
        raise RuntimeError(f"Git {args[0]} failed (exit {proc.returncode})")
    return proc


def ref(where, name="HEAD"):
    return git(where, "rev-parse", "--verify", name).stdout.decode().strip()


def repository():
    return Path(os.fsdecode(git(Path.cwd(), "rev-parse", "--show-toplevel").stdout.rstrip(b"\n"))).resolve()


def project_notes(root):
    roots = git(root, "rev-list", "--max-parents=0", "HEAD", check=False).stdout.decode().splitlines()
    project = min(roots, default=None)

    def in_scope(frontmatter):
        # YAML allows a quoted key, and a comment after any whitespace.
        fields = {key.rstrip().strip("\"'"): value for key, value in
                  (line.split(":", 1) for line in frontmatter.splitlines() if ":" in line)}
        fields.update({key: fields[key].split("#")[0] for key in ("project", "git_revision") if key in fields})
        declared = fields.get("project")
        if declared is not None and declared.strip().strip("\"'") not in {"global", project}:
            return False
        revision = fields.get("git_revision", "").strip().strip("\"'")
        if "autorouter_record" in fields and declared is not None:
            return True
        if not re.fullmatch(r"[0-9a-fA-F]{4,64}", revision):
            return True
        return git(root, "cat-file", "-e", f"{revision}^{{commit}}", check=False).returncode == 0

    return in_scope


class Project:
    def __init__(self, root, revision):
        self.root, self.revision = root, revision
        self.entries = {}
        self.blobs = {}
        for record in git(root, "ls-tree", "-r", "-z", revision).stdout.split(b"\0"):
            if not record:
                continue
            info, path = record.split(b"\t", 1)
            mode, kind, oid = info.decode().split()
            self.entries[os.fsdecode(path)] = (mode, kind, oid)

    def validate_path(self, name):
        path_name(name)
        entry = self.entries.get(name, ("100644", "blob", None))
        parents = PurePosixPath(name).parents
        if entry[0] not in ("100644", "100755") or any(p.as_posix() in self.entries for p in parents):
            raise ValueError(f"{name} must be a regular file beneath the repository root")
        if entry[2] is None and any(p.startswith(name + "/") for p in self.entries):
            raise ValueError(f"{name} is a directory")

    def read(self, name):
        self.validate_path(name)
        entry = self.entries.get(name)
        if entry is None:
            return {"path": name, "blob": None, "text": None}
        oid = entry[2]
        if oid not in self.blobs:
            size = int(git(self.root, "cat-file", "-s", oid).stdout)
            if size > MAX_FILE:
                raise ValueError(f"{name} exceeds the whole-file context limit")
            try:
                content = git(self.root, "cat-file", "blob", oid).stdout.decode()
            except UnicodeDecodeError as error:
                raise ValueError(f"{name} is not UTF-8 text") from error
            if "\x00" in content or SECRET.search(content):
                raise ValueError(f"{name} contains binary or credential-like content")
            if len(self.blobs) >= 128:
                self.blobs.pop(next(iter(self.blobs)))
            self.blobs[oid] = content
        return {"path": name, "blob": oid, "text": self.blobs[oid]}

    def candidates(self, objective, limit=8):
        words = set(re.findall(r"[a-zA-Z][a-zA-Z0-9_]{2,}", objective.lower()))
        ranked = []
        for name, (mode, _, _) in self.entries.items():
            terms = set(re.findall(r"[a-zA-Z][a-zA-Z0-9_]{2,}", name.lower()))
            rank = len(words & terms)
            if rank and mode in ("100644", "100755"):
                try:
                    path_name(name)
                except ValueError:
                    continue
                ranked.append((-rank, name))
        return [name for _, name in sorted(ranked)[:limit]]


class Staging:
    def __init__(self, project, directory):
        self.project, self.directory = project, directory
        self.repo = directory / "git"
        if not (self.repo / "HEAD").exists():
            self.repo.mkdir(mode=0o700, exist_ok=True)
            object_format = git(project.root, "rev-parse", "--show-object-format").stdout.decode().strip()
            git(self.repo, "init", "--bare", "--template=", "--object-format=" + object_format)
            root = git(project.root, "rev-parse", "--path-format=absolute", "--git-path", "objects")
            (self.repo / "objects/info/alternates").write_bytes(root.stdout)
        git(self.repo, "update-ref", "refs/heads/base", project.revision)

    def worktree(self, label, revision, *, checkout=True):
        path = self.directory / label
        self.remove(label)
        args = [] if checkout else ["--no-checkout"]
        git(self.repo, "worktree", "add", "--detach", "--quiet", *args, str(path), revision)
        return path

    def remove(self, label):
        path = self.directory / label
        if path.is_dir():
            git(self.repo, "worktree", "remove", "--force", str(path))

    def commit(self, label, base, edits, objective):
        path = self.worktree(label, base, checkout=False)
        git(path, "read-tree", base)
        project = self.project if base == self.project.revision else Project(self.repo, base)
        for edit in edits:
            name, content = edit["path"], edit["text"]
            project.validate_path(name)
            old = project.entries.get(name)
            if content is None:
                if old is None:
                    raise ValueError("Cannot delete an absent file")
                git(path, "update-index", "--force-remove", "--", name)
            else:
                mode = old[0] if old else "100644"
                oid = git(path, "hash-object", "-w", "--no-filters", "--stdin",
                          data=content.encode()).stdout.decode().strip()
                git(path, "update-index", "--add", "--cacheinfo", f"{mode},{oid},{name}")
        tree = git(path, "write-tree").stdout.decode().strip()
        paths = {os.fsdecode(p) for p in git(path, "diff", "--cached", "--no-ext-diff",
                                           "--name-only", "--no-renames", "-z", base).stdout.split(b"\0") if p}
        if not paths <= {e["path"] for e in edits}:
            raise ValueError("Staged changes exceed file ownership")
        if paths:
            commit = git(path, "commit-tree", tree, "-p", base, "-m", objective).stdout.decode().strip()
            git(self.repo, "update-ref", "refs/heads/results/" + label, commit)
        else:
            commit = base
        return commit, paths

    def patch(self, base, commit):
        patch = git(self.repo, "diff", "--no-ext-diff", "--no-textconv", "--no-renames",
                    "--binary", base, commit).stdout
        if len(patch) > MAX_PATCH:
            raise ValueError("Patch exceeds the integration limit")
        return patch



@dataclass
class Verification:
    argv: list[str]
    exit_code: int
    passed: bool
    elapsed: float
    log: str
    sha256: str


def verification_argv(command, path, timeout, *, writable=False, mounts=(), toolchain=None, build=None):
    extra = [arg for source, target in mounts for arg in ("--ro-bind", str(source), target)]
    bins, environment = [], {}
    if toolchain:
        if build is None:
            raise ValueError("A toolchain needs a disposable build directory")
        environment = {**toolchain.env, "TMPDIR": "/tmp", "XDG_CACHE_HOME": "/build/cache"}
        # Writable build space first, so read-only dependency caches can be bound inside it.
        extra += ["--bind", str(build), "/build"]
        for source, target in toolchain.mounts:
            extra += ["--ro-bind", source, target]
        bins = toolchain.bins
        if toolchain.libs:
            environment["LD_LIBRARY_PATH"] = ":".join(toolchain.libs)
    binary = shutil.which("bwrap", path=os.defpath)
    if not binary or not Path("/usr/bin/prlimit").is_file() or os.name != "posix":
        raise RuntimeError("Verified writes require Linux Bubblewrap and prlimit")
    if not command or not re.fullmatch(r"[A-Za-z0-9_.+-]+", command[0]):
        raise ValueError("Verification executable must be a system command name")
    search = ":".join([*bins, os.defpath])
    system_command = shutil.which(command[0], path=search)
    if not system_command:
        raise ValueError(f"Verification command {command[0]} is not on the system PATH or a registered toolchain")
    system = []
    for directory in ("/usr", "/bin", "/lib", "/lib64"):
        if os.path.isdir(directory):
            system.extend(("--ro-bind", directory, directory))
    if toolchain:
        # Compiler driver symlinks and the dynamic loader cache; nothing else from /etc.
        for item in ("/etc/alternatives", "/etc/ld.so.cache"):
            system.extend(("--ro-bind-try", item, item))
    return [
        binary, "--unshare-all", "--die-with-parent", "--cap-drop", "ALL",
        "--clearenv", *system, "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
        "--bind" if writable else "--ro-bind", str(path), "/repo", *extra, "--chdir", "/repo",
        *(arg for key, value in environment.items() for arg in ("--setenv", key, value)),
        "--setenv", "HOME", "/tmp", "--setenv", "PATH", search,
        "--setenv", "LANG", "C.UTF-8", "--setenv", "PYTHONDONTWRITEBYTECODE", "1",
        "--", "/usr/bin/prlimit", f"--cpu={max(1, int(timeout)) * (os.cpu_count() or 1 if toolchain else 1)}",
        # Compilers need far larger files and address space than a bare test command.
        *(("--fsize=4294967296", "--as=68719476736", "--nofile=4096") if toolchain else
          ("--fsize=1048576", "--as=2147483648", "--nofile=256")),
        "--", system_command, *command[1:],
    ]


def verify(command, path, log, timeout, *, writable=False, mounts=(), toolchain=None, build=None):
    args = verification_argv(command, path, timeout, writable=writable, mounts=mounts, toolchain=toolchain,
                             build=build)
    started = time.monotonic()
    with log.open("wb") as stream:
        process = subprocess.Popen(args, env=child_env(), stdin=subprocess.DEVNULL,
                                   stdout=stream, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = process.wait(timeout=timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            if isinstance(error, KeyboardInterrupt):
                raise
            code = 124
    output = log.read_bytes()
    empty_unittest = "unittest" in command and bool(re.search(rb"(?m)^Ran 0 tests in ", output))
    return Verification(command, code, code == 0 and not empty_unittest,
                        round(time.monotonic() - started, 3), log.name, hashlib.sha256(output).hexdigest())
