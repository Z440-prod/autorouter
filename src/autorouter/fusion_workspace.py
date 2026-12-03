"""Multi-repository registration, dirty-tree handling and recoverable publication.

Registration is the authorization: nothing outside the primary repository is read unless it is listed here or
on the command line. The user's index, working tree and HEAD are never modified.
"""
import json
import os
from pathlib import Path
import re
import subprocess

from .fusion_git import SENSITIVE, git, ref
from .hosts import atomic
from .memory import SECRET
from .universal import workspace_dir

DIRTY_MODES = ("ask", "committed", "snapshot")


def file_has_secret(path, window=1_000_000, overlap=8_192):
    """Scan a file of any size; windows overlap so a credential on a boundary is still seen."""
    with path.open("rb") as stream:
        tail = b""
        while chunk := stream.read(window):
            if SECRET.search((tail + chunk).decode(errors="ignore")):
                return True
            tail = chunk[-overlap:]
    return False


def uncommitted(root):
    """Modified, staged and untracked paths. --no-optional-locks keeps the user's index byte-identical."""
    out = git(root, "--no-optional-locks", "status", "--porcelain", "-z", "--untracked-files=all").stdout
    return [item[3:].decode(errors="replace") for item in out.split(b"\0") if len(item) > 3 and item[2:3] == b" "]


def snapshot(root, store):
    """Commit the current working tree into a private bare repository; the user's repository is only read."""
    root, store = Path(root), Path(store)
    head = ref(root)
    store.mkdir(parents=True, mode=0o700, exist_ok=True)
    object_format = git(root, "rev-parse", "--show-object-format").stdout.decode().strip()
    git(store, "init", "--bare", "--template=", "--object-format=" + object_format)
    objects = git(root, "rev-parse", "--path-format=absolute", "--git-path", "objects").stdout
    (store / "objects/info/alternates").write_bytes(objects)
    exclude = git(root, "rev-parse", "--path-format=absolute", "--git-path", "info/exclude").stdout.decode().strip()

    def run(*args):
        return git(store, "-c", "core.bare=false", "-c", "core.excludesFile=" + exclude,
                   "--work-tree=" + str(root), *args).stdout

    run("read-tree", head)
    run("add", "-A", "--", ".")
    withheld = []
    for raw in run("diff", "--cached", "--name-only", "--no-renames", "-z", head).split(b"\0"):
        name = os.fsdecode(raw)
        path = root / name
        if not name:
            continue
        secret = bool(SENSITIVE.search(name)) and not re.match(r"(?:.*/)?\.git(?:ignore|attributes|hub)", name)
        if not secret and path.is_file() and not path.is_symlink():
            secret = file_has_secret(path)
        if secret:
            withheld.append(name)
            run("reset", "-q", head, "--", name)
    tree = run("write-tree").decode().strip()
    commit = run("commit-tree", tree, "-p", head, "-m", "AutoRouter snapshot of uncommitted work").decode().strip()
    git(store, "update-ref", "refs/heads/snapshot", commit)
    return {"base": commit, "head": head, "source": str(store), "withheld": withheld}


def pin(name, path, mode, store):
    """Decide which revision a task sees for one repository."""
    path = Path(path)
    dirty = uncommitted(path)
    head = ref(path)
    record = {"path": str(path), "base": head, "head": head, "source": str(path), "uncommitted": len(dirty),
              "dirty_mode": "clean"}
    if not dirty:
        return record
    if mode == "snapshot":
        return {**record, **snapshot(path, store), "dirty_mode": "snapshot"}
    if mode == "committed":
        return {**record, "dirty_mode": "committed"}
    raise ValueError(
        f"Repository {name} has {len(dirty)} uncommitted paths. Choose --dirty snapshot (include them in an "
        "isolated copy) or --dirty committed (work from HEAD only). Your files are not modified either way.")


def config_path(root):
    return workspace_dir(Path(root)) / "fusion-workspace.json"


def load(root):
    data = {"repos": {}, "toolchains": {}, "verify": {}, "dirty": "ask"}
    try:
        data.update(json.loads(config_path(root).read_text()))
    except FileNotFoundError:
        pass
    return data


def update(root, action, name="main", values=()):
    """One operator edit to the saved workspace."""
    from .fusion_agent import repo_specs
    from . import fusion_toolchain
    data = load(root)
    if action == "add-repo":
        repo_specs([f"{name}={values[0]}"], Path(root))
        data["repos"][name] = str(Path(values[0]).expanduser().resolve())
    elif action == "remove-repo":
        for section in ("repos", "toolchains", "verify"):
            data[section].pop(name, None)
    elif action in ("toolchain", "verify"):
        if name != "main" and name not in data["repos"]:
            raise ValueError(f"Register repository {name} first")
        if action == "toolchain" and list(values) == ["suggested"]:
            values = fusion_toolchain.discover(data["repos"].get(name, root))
            if not values:
                raise ValueError(f"No toolchain is suggested for {name}")
        if action == "toolchain" and values:
            fusion_toolchain.resolve(values)
        section = "toolchains" if action == "toolchain" else "verify"
        if not values:
            data[section].pop(name, None)  # no value clears the entry
        elif action == "toolchain":
            data[section][name] = list(values)
        else:  # each verify call adds one command
            data[section][name] = list(dict.fromkeys([*data[section].get(name, []), *values]))
    elif action == "dirty":
        if values[0] not in DIRTY_MODES:
            raise ValueError("Use ask, committed or snapshot")
        data["dirty"] = values[0]
    else:
        raise ValueError("Unknown workspace action")
    config_path(root).parent.mkdir(parents=True, exist_ok=True)
    atomic(config_path(root), json.dumps(data, indent=1).encode())
    return data


def describe(root, tasks=()):
    """Current state of every registered repository, for the operator."""
    from . import fusion_toolchain
    data = load(root)
    rows = []
    for name, path in {"main": str(root), **data["repos"]}.items():
        row = {"name": name, "path": path, "toolchains": data["toolchains"].get(name, []),
               "verify": data["verify"].get(name, [])}
        try:
            row.update(revision=ref(Path(path))[:12], uncommitted=len(uncommitted(Path(path))),
                       suggested_toolchains=fusion_toolchain.discover(path))
        except (RuntimeError, OSError, subprocess.SubprocessError) as error:
            row["error"] = str(error)
        row["tasks"] = [{"id": t["id"], "status": t["status"]} for t in tasks
                        if name == "main" or name in t.get("repos", {})][:5]
        rows.append(row)
    return {"dirty": data["dirty"], "repositories": rows}


# ---- recoverable publication ------------------------------------------------------------------
# Git offers no transaction across repositories. All objects are staged and every precondition checked before
# the first ref is created; each step is journalled, and a failure removes only the refs this task created.

def _write(journal, data):
    atomic(journal, json.dumps(data, indent=1).encode())


def _current(path, branch):
    found = git(path, "rev-parse", "--verify", "--quiet", branch, check=False)
    return found.stdout.decode().strip() if found.returncode == 0 else None


def publish(journal, task, entries):
    """entries: [{name, path, staging, commit, head}]. Returns {name: branch}."""
    journal = Path(journal)
    branch = "refs/heads/autorouter/fusion/" + task
    data = {"task": task, "branch": branch, "status": "preparing",
            "repos": [{**{k: str(v) for k, v in e.items()}, "state": "pending"} for e in entries]}
    _write(journal, data)
    try:
        for item in data["repos"]:
            if ref(Path(item["path"])) != item["head"]:
                raise RuntimeError(f"Repository {item['name']} HEAD changed. Verified changes are kept in the task artifacts")
            if _current(item["path"], branch) not in (None, item["commit"]):
                raise RuntimeError(f"Repository {item['name']} already has {branch} at another commit")
            git(item["path"], "fetch", "--no-write-fetch-head", "--no-tags", "--no-auto-maintenance",
                item["staging"], item["commit"])
    except (RuntimeError, OSError, subprocess.SubprocessError):
        data["status"] = "aborted"
        _write(journal, data)
        raise
    data["status"] = "committing"
    _write(journal, data)
    return _commit(journal, data)


def _commit(journal, data):
    branch = data["branch"]
    try:
        for item in data["repos"]:
            if _current(item["path"], branch) == item["commit"]:
                item["state"] = "published"
                continue
            item["state"] = "creating"
            _write(journal, data)
            operations = f"start\nverify HEAD {item['head']}\ncreate {branch} {item['commit']}\nprepare\ncommit\n"
            git(item["path"], "update-ref", "--stdin", data=operations.encode())
            item["state"] = "published"
            _write(journal, data)
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        rollback(journal, data)
        raise RuntimeError(f"Publication failed and was rolled back: {error}") from error
    data["status"] = "complete"
    _write(journal, data)
    return {item["name"]: branch for item in data["repos"]}


def rollback(journal, data=None):
    """Delete only branches that still point at this task's commit. Anything else is left for the user."""
    journal = Path(journal)
    data = data or json.loads(journal.read_text())
    clean = True
    for item in data["repos"]:
        found = _current(item["path"], data["branch"])
        if found == item["commit"]:
            result = git(item["path"], "update-ref", "-d", data["branch"], item["commit"], check=False)
            item["state"] = "rolled-back" if result.returncode == 0 else "needs-attention"
        elif found is None:
            item["state"] = "rolled-back"
        else:
            item["state"] = "needs-attention"
        clean = clean and item["state"] == "rolled-back"
    data["status"] = "rolled-back" if clean else "needs-recovery"
    _write(journal, data)
    return data


def recover(journal):
    """Finish an interrupted publication; if a precondition no longer holds it is rolled back."""
    data = json.loads(Path(journal).read_text())
    if data["status"] == "complete":
        return {item["name"]: data["branch"] for item in data["repos"]}
    if data["status"] != "committing":
        raise RuntimeError(f"Publication is {data['status']}; resume the task to prepare it again")
    return _commit(Path(journal), data)
