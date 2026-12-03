"""Information integrity: anything shortened says so, says by how much, and stays retrievable.

Callers redact credentials before text reaches this module; an artifact holds exactly what may be shown."""
import hashlib
import os
from pathlib import Path
import re

IMPORTANT = re.compile(r"(?i)\b(?:error|fail(?:ed|ure)?|exception|traceback|panic|assert\w*|warning|critical|"
                       r"vulnerab\w*|severity|denied|CWE-\d+)\b|error\[E\d+\]")
KEPT = 2_000  # characters of diagnostic lines rescued from the omitted middle


def digest(text):
    return hashlib.sha256(text.encode("utf-8", "surrogateescape")).hexdigest()


def save(directory, text):
    """Store the full text under its own hash, owner-only. Returns the artifact ID."""
    name = digest(text)
    folder = Path(directory) / "artifacts"
    folder.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = folder / (name + ".txt")
    data = text.encode("utf-8", "surrogateescape")
    if not path.is_file() or path.read_bytes() != data:
        temporary = path.with_suffix(f".{os.getpid()}.tmp")
        with open(os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "wb") as stream:
            stream.write(data)
        os.replace(temporary, path)
    return name


def load(directory, artifact):
    if not re.fullmatch(r"[0-9a-f]{64}", str(artifact)):
        raise ValueError("Unknown artifact ID")
    path = Path(directory) / "artifacts" / (artifact + ".txt")
    if not path.is_file() or path.is_symlink():
        raise ValueError("Unknown artifact ID")
    text = path.read_bytes().decode("utf-8", "surrogateescape")
    if digest(text) != artifact:
        raise ValueError("Artifact content no longer matches its hash")
    return text


def excerpt(text, limit, directory=None):
    """text itself when it fits; otherwise head, diagnostic lines, tail and an explicit PARTIAL notice."""
    if len(text) <= limit:
        return text
    half = max(1, (limit - KEPT) // 2) if limit > 2 * KEPT else limit // 2
    middle = text[half:-half]
    rescued, room = [], KEPT if limit > 2 * KEPT else 0
    matches = [line for line in middle.splitlines() if IMPORTANT.search(line)]
    for line in matches:
        if len(line) + 1 > room:
            break
        rescued.append(line)
        room -= len(line) + 1
    note = (f"[PARTIAL: {len(middle)} of {len(text)} characters omitted here; original {len(text.encode(errors='replace'))} "
            f"bytes, sha256 {digest(text)}.")
    note += (f' Full text: read_output(id="{save(directory, text)}", offset=0).' if directory is not None
             else " No artifact was stored; narrow the request to see the rest.")
    if matches:
        note += f" {len(rescued)} of {len(matches)} diagnostic lines from the omitted part follow."
    return text[:half] + "\n" + note + "]\n" + "".join(line + "\n" for line in rescued) + text[-half:]


def bounded(items, count, chars, directory=None):
    """A list shortened for a handoff, with the omission stated as its last entry."""
    items = [str(item) for item in items]
    out = [excerpt(item, chars, directory) for item in items[:count]]
    if len(items) > count:
        rest = "\n".join(items)
        where = f' Full list: read_output(id="{save(directory, rest)}").' if directory is not None else ""
        out.append(f"[PARTIAL: {len(items) - count} of {len(items)} items omitted.{where}]")
    return out
