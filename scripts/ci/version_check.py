#!/usr/bin/env python3
"""The tag must name the version the checked-out sources declare. Usage: version_check.py vX.Y.Z[-rc.N]"""
from pathlib import Path
import re
import sys
import tomllib


def expected(tag):
    match = re.fullmatch(r"v(\d+\.\d+\.\d+)(?:-rc\.(\d+))?", tag)
    if not match:
        raise ValueError("tag must look like v1.2.3 or v1.2.3-rc.1")
    return match[1] + (f"rc{match[2]}" if match[2] else "")


def main(tag):
    found = tomllib.loads(Path("pyproject.toml").read_text())["project"]["version"]
    if found != expected(tag):
        sys.exit(f"tag {tag} does not match the project version {found}")
    print(f"version {found} matches {tag}")


if __name__ == "__main__":
    main(sys.argv[1])
