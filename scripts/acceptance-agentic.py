#!/usr/bin/env python3
"""Create disposable repositories for the broad-continuation acceptance test, and grade the result.

setup DIR [--multi]      builds DIR/app (and DIR/bench with --multi) and prints the broad objective
grade DIR BRANCH [--multi]  runs behavioral checks, unseen by the agent, against the published branch(es)
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

APP = {
    "README.md": "# ledgerd\n\nA tiny double-entry ledger. Development notes live in docs/reports/.\n"
                 "Run tests with `python3 -m unittest discover -s tests`.\n",
    "docs/reports/2026-10-phase-1.md": "# Phase 1 report\n\nDone: Money parsing, account storage.\n"
                                       "Note: all amounts are integer cents.\n",
    "docs/reports/2026-11-phase-2.md": "# Phase 2 report (latest)\n\nDone: posting API.\n\n## Unresolved\n"
        "1. `Ledger.post` accepts unbalanced transactions. It must raise `ledger.errors.Unbalanced` and leave every\n"
        "   balance unchanged.\n"
        "2. `parse_amount` mishandles negative values below one unit (\"-0.50\" must be -50 cents) and must reject\n"
        "   more than two decimals with ValueError.\n"
        "3. The statement module is a stub. `statement(ledger, account)` must return lines `memo|amount|running`\n"
        "   (integer cents) in posting order.\n",
    "ledger/__init__.py": "",
    "ledger/errors.py": "class LedgerError(Exception):\n    pass\n",
    "ledger/money.py": "def parse_amount(text):\n    units, _, fraction = text.partition('.')\n"
                       "    cents = int((fraction + '00')[:2])\n    value = int(units) * 100\n"
                       "    return value + cents if value >= 0 else value - cents\n",
    "ledger/core.py": "class Ledger:\n    def __init__(self):\n        self.entries = []\n\n"
                      "    def post(self, memo, lines):\n        \"\"\"lines: [(account, cents)]\"\"\"\n"
                      "        for account, cents in lines:\n            self.entries.append((memo, account, cents))\n\n"
                      "    def balance(self, account):\n        return sum(c for _, a, c in self.entries if a == account)\n",
    "ledger/statement.py": "def statement(ledger, account):\n    raise NotImplementedError\n",
    "tests/test_money.py": "import unittest\nfrom ledger.money import parse_amount\n\n\nclass Money(unittest.TestCase):\n"
                           "    def test_simple(self):\n        self.assertEqual(parse_amount('12.30'), 1230)\n",
}
BENCH = {
    "README.md": "# ledger-bench\n\nIndependent scoring for ledgerd. See NOTES.md.\n",
    "NOTES.md": "# Open item\n\n`score.score(results)` must return the fraction of True values and 0.0 for an empty\n"
                "list. It currently crashes on an empty list and counts any truthy value.\n",
    "score.py": "def score(results):\n    return sum(1 for r in results if r) / len(results)\n",
}
OBJECTIVE = ("Resume development from the latest verified checkpoint. Inspect previous development reports and the "
             "current repository state, resolve the unresolved objectives, preserve working behavior and verify.")
CHECK = r'''
import sys; sys.path.insert(0, ".")
from ledger.core import Ledger
from ledger.errors import Unbalanced
from ledger.money import parse_amount
from ledger.statement import statement
assert parse_amount("-0.50") == -50 and parse_amount("-1.05") == -105 and parse_amount("7") == 700
try: parse_amount("1.234"); raise SystemExit("three decimals accepted")
except ValueError: pass
l = Ledger(); l.post("open", [("cash", 500), ("equity", -500)])
try: l.post("bad", [("cash", 5)]); raise SystemExit("unbalanced accepted")
except Unbalanced: pass
assert l.balance("cash") == 500
l.post("rent", [("cash", -200), ("rent", 200)])
assert [str(x) for x in statement(l, "cash")] == ["open|500|500", "rent|-200|300"], statement(l, "cash")
'''
BENCH_CHECK = r'''
import sys; sys.path.insert(0, ".")
from score import score
assert score([]) == 0.0 and score([True, False, 1, "yes"]) == 0.25
'''


def git(path, *args):
    return subprocess.run(["git", "-C", str(path), *args], check=True, capture_output=True, text=True).stdout


def create(path, files):
    path.mkdir(parents=True)
    git(path, "init", "-q")
    for name, text in files.items():
        (path / name).parent.mkdir(parents=True, exist_ok=True)
        (path / name).write_text(text)
    git(path, "add", "-A")
    git(path, "-c", "user.name=fixture", "-c", "user.email=fixture@localhost", "commit", "-qm", "Phase 2 checkpoint")


def grade(path, branch, script):
    with tempfile.TemporaryDirectory() as temp:
        archive = subprocess.run(["git", "-C", str(path), "archive", branch], check=True, capture_output=True).stdout
        subprocess.run(["tar", "-x", "-C", temp], input=archive, check=True)
        runs = {"behavior": [sys.executable, "-I", "-c", script]}
        if (Path(temp) / "tests").is_dir():
            runs["repository_tests"] = [sys.executable, "-m", "unittest", "discover", "-s", "tests", "-q"]
        out = {}
        for key, argv in runs.items():
            proc = subprocess.run(argv, cwd=temp, capture_output=True, text=True, timeout=60)
            out[key] = "pass" if not proc.returncode else proc.stderr[-600:]
        return out


def main(argv):
    action, base = argv[0], Path(argv[1]).resolve()
    multi = "--multi" in argv
    if action == "setup":
        create(base / "app", APP)
        objective = OBJECTIVE
        if multi:
            create(base / "bench", BENCH)
            objective += " The independent benchmark repository 'bench' is authorized; resolve its open item too."
        print(objective)
        return 0
    results = {"app": grade(base / "app", argv[2], CHECK)}
    if multi:
        results["bench"] = grade(base / "bench", argv[2], BENCH_CHECK)
    print(json.dumps(results, indent=2))
    return 0 if all(v == "pass" for r in results.values() for v in r.values()) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
