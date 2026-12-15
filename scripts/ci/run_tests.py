#!/usr/bin/env python3
"""Run the Python suite and fail on any skip that is not explicitly expected: a skipped test verified nothing."""
import re
import sys
import unittest

ALLOWED = (r"Graphify is not installed", r"Claude Code is not installed", r"AgentShield is not installed")  # optional third-party programs


def main():
    suite = unittest.defaultTestLoader.discover("tests")
    result = unittest.TextTestRunner(verbosity=1, buffer=True).run(suite)
    unexpected = [(str(test), why) for test, why in result.skipped
                  if not any(re.search(pattern, why) for pattern in ALLOWED)]
    for test, why in result.skipped:
        print(f"skipped: {test}: {why}")
    if unexpected:
        print(f"FAILED: {len(unexpected)} tests were skipped for an unexpected reason")
    sys.exit(0 if result.wasSuccessful() and not unexpected and result.testsRun else 1)


if __name__ == "__main__":
    main()
