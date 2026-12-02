"""Explicit, read-only development toolchains for the isolated verifier.

Nothing is mounted unless the operator names it. A specification is a path, `rust` / `rust:VERSION`, or the
name of a saved profile. Mounts are read-only; the only writable places are the disposable candidate copy and
a disposable /build directory. Home directories, repositories and credential locations are refused.
"""
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

from .hosts import atomic
from .universal import state_root

FORBIDDEN = {".ssh", ".aws", ".gnupg", ".codex", ".claude", ".config", ".docker", ".kube", ".netrc", ".password-store",
             "keyrings", ".mozilla", ".git", ".env", ".npmrc", ".pypirc", "credentials", "credentials.toml",
             "id_rsa", "id_ed25519", "auth.json"}
SYSTEM_PARENTS = (Path("/usr"), Path("/opt"))


@dataclass
class Toolchain:
    """Resolved sandbox additions. `mounts` are (host, sandbox) read-only pairs."""
    mounts: list = field(default_factory=list)
    bins: list = field(default_factory=list)
    libs: list = field(default_factory=list)
    env: dict = field(default_factory=dict)
    sources: list = field(default_factory=list)  # editable-install paths on the host, to be remapped
    labels: list = field(default_factory=list)

    def merge(self, other):
        for name in ("mounts", "bins", "libs", "sources", "labels"):
            mine = getattr(self, name)
            mine.extend(item for item in getattr(other, name) if item not in mine)
        self.env.update(other.env)
        return self

    def __bool__(self):
        return bool(self.mounts or self.labels)


def checked(path):
    """A directory that is safe to expose read-only, or an explanation of why not."""
    given = Path(path).expanduser()
    if not given.is_absolute():
        given = Path.cwd() / given
    real = given.resolve()
    home = Path.home().resolve()
    if not real.is_dir():
        raise ValueError(f"Toolchain {path} is not a directory")
    if real == Path("/") or real == home or real in home.parents:
        raise ValueError(f"Refusing to mount {real}: it exposes a whole home or filesystem")
    if len(real.parts) < 3 and real not in SYSTEM_PARENTS:
        raise ValueError(f"Refusing to mount the top-level directory {real}")
    if any(part in FORBIDDEN for part in (*real.parts, *given.parts)):
        raise ValueError(f"Refusing to mount {real}: it is a credential or configuration location")
    found = sorted(FORBIDDEN.intersection(os.listdir(real)))
    if found:
        raise ValueError(f"Refusing to mount {real}: it contains {found[0]}")
    return real


def venv_toolchain(path):
    real = checked(path)
    config = dict(line.split("=", 1) for line in (real / "pyvenv.cfg").read_text().splitlines() if "=" in line)
    config = {k.strip(): v.strip() for k, v in config.items()}
    result = Toolchain(mounts=[(str(real), str(real))], bins=[str(real / "bin")], env={"VIRTUAL_ENV": str(real)},
                       labels=[f"python venv {real.name} ({config.get('version', '?')})"])
    # An interpreter outside the system directories (pyenv, uv) needs its installation prefix as well.
    interpreter = (real / "bin/python3").resolve()
    if interpreter.exists() and not str(interpreter).startswith("/usr/"):
        prefix = checked(interpreter.parent.parent)
        result.mounts.append((str(prefix), str(prefix)))
    for pth in real.glob("lib/python*/site-packages/*.pth"):
        for line in pth.read_text(errors="replace").splitlines():
            line = line.strip()
            if line.startswith("/") and not line.startswith(str(real)):
                result.sources.append(line)
    result.env["PYO3_PYTHON"] = str(real / "bin/python3")
    return result


def cargo_home():
    return Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")


def rust_toolchain(version=None):
    rustup = shutil.which("rustup") or str(cargo_home() / "bin/rustup")
    try:
        argv = ([rustup, "which", *(["--toolchain", version] if version else []), "rustc"] if Path(rustup).is_file()
                else ["rustc", "--print", "sysroot"])
        out = subprocess.run(argv, capture_output=True, text=True, timeout=20, check=True).stdout.strip()
    except (OSError, subprocess.SubprocessError) as error:
        raise ValueError(f"Rust toolchain {version or 'default'} is not installed") from error
    sysroot = checked(Path(out).parent.parent if Path(rustup).is_file() else out)
    result = Toolchain(mounts=[(str(sysroot), str(sysroot))], bins=[str(sysroot / "bin")],
                       env={"CARGO_HOME": "/build/cargo-home", "CARGO_TARGET_DIR": "/build/target",
                            "CARGO_NET_OFFLINE": "true", "RUSTC": str(sysroot / "bin/rustc"),
                            "RUSTDOC": str(sysroot / "bin/rustdoc")},
                       labels=[f"rust {sysroot.name.split('-')[0]}"])
    # Offline dependency cache: only the crate directories, never Cargo's configuration or credential files.
    for relative in ("registry/index", "registry/cache", "registry/src", "git/db", "git/checkouts"):
        source = cargo_home() / relative
        if source.is_dir():
            result.mounts.append((str(source.resolve()), "/build/cargo-home/" + relative))
    return result


def directory_toolchain(path):
    real = checked(path)
    bins = [str(real / "bin")] if (real / "bin").is_dir() else [str(real)]
    libs = [str(p) for p in (real / "lib", real / "lib64") if p.is_dir()]
    return Toolchain(mounts=[(str(real), str(real))], bins=bins, libs=libs, labels=[f"directory {real.name}"])


def profiles_path():
    return state_root().parent / "toolchains.json"


def profiles():
    try:
        return json.loads(profiles_path().read_text())
    except FileNotFoundError:
        return {}


def one(spec):
    if spec == "none":
        return Toolchain()  # the operator's explicit choice of system tools only
    match = re.fullmatch(r"rust(?::([A-Za-z0-9._-]+))?", spec)
    if match:
        return rust_toolchain(match[1])
    path = Path(spec).expanduser()
    if (path / "pyvenv.cfg").is_file():
        return venv_toolchain(path)
    return directory_toolchain(path)


def resolve(specs):
    """Merge several specifications; saved profile names expand to their members."""
    result, saved = Toolchain(), profiles()
    for spec in specs:
        for item in saved.get(spec, [spec]):
            result.merge(one(item))
    return result


def save_profile(name, specs):
    if not re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", name) or name == "rust":
        raise ValueError("Profile names are short lowercase words (not 'rust')")
    data = profiles()
    if specs:
        stored = [s if re.fullmatch(r"none|rust(:[A-Za-z0-9._-]+)?", s) else str(Path(s).expanduser().absolute())
                  for s in specs]
        resolve(stored)  # validate now; mounts are validated again every time they are used
        data[name] = stored
    else:
        data.pop(name, None)
    profiles_path().parent.mkdir(parents=True, exist_ok=True)
    atomic(profiles_path(), json.dumps(data, indent=1).encode())
    return data


def discover(root):
    """Suggestions only; the operator must still name them."""
    root = Path(root)
    found = []
    for name in (".venv", "venv"):
        if (root / name / "pyvenv.cfg").is_file():
            found.append(str(root / name))
    if (root / "Cargo.toml").is_file():
        text = "".join(p.read_text(errors="replace") for p in
                       [*root.glob("rust-toolchain*"), *root.glob(".github/workflows/*.yml")])
        version = re.search(r"cargo \+([0-9][0-9.]+)|toolchain install ([0-9][0-9.]+)|channel *= *\"([^\"]+)\"", text)
        found.append("rust:" + next(g for g in version.groups() if g) if version else "rust")
    return found
