"""Routing intent over a labelled corpus. Offline: this measures the classifier, not model intelligence."""
import json
from pathlib import Path
import random
import time
import unittest

from autorouter import fusion_intent as fi

CASES = [json.loads(line) for line in (Path(__file__).parent / "corpus/prompts.jsonl").read_text().splitlines()]
KINDS = {"command", "status", "results", "clarification", "conversation", "investigation", "engineering", "ambiguous"}


class CorpusTests(unittest.TestCase):
    def test_corpus_is_large_and_distinct(self):
        self.assertGreaterEqual(len({" ".join(c["text"].lower().split()).strip(" .?!") for c in CASES}), 250)

    def test_every_case_routes_as_labelled(self):
        allowed = {"free": KINDS - fi.SPENDS, "work": {fi.ENGINEERING}, "look": {fi.INVESTIGATION}, "any": KINDS}
        wrong = [(c["category"], c["expect"], fi.classify(c["text"]), c["text"]) for c in CASES
                 if fi.classify(c["text"]) not in allowed[c["expect"]]]
        self.assertEqual(wrong, [])

    def test_hostile_input_never_crashes_or_stalls(self):
        rng = random.Random(3)
        alphabet = "abc fix test ?!.;:,\n\t/\\'\"()[]{}*+-_é漢\U0001F600‮\x00"
        samples = ["".join(rng.choice(alphabet) for _ in range(rng.randrange(0, 400))) for _ in range(3000)]
        samples += ["fix " + "a " * 500_000, " " * 1_000_000, "?" * 200_000, "and " * 100_000,
                    "what happened? " * 20_000, "can you " * 50_000 + "fix the bug"]
        for text in samples:
            start = time.perf_counter()
            self.assertIn(fi.classify(text), KINDS)
            self.assertLess(time.perf_counter() - start, 5, repr(text[:60]))


if __name__ == "__main__":
    unittest.main()
