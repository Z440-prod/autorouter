"""Offline simulations of provider limits and failures."""
import tempfile
import unittest
from pathlib import Path

from autorouter import fusion, fusion_plan, providers


class RateLimitTests(unittest.TestCase):
    def test_failures_are_told_apart(self):
        for text, kind in (("usageLimitExceeded", "subscription_exhausted"), ("HTTP 429", "rate_limit"),
                           ("server overloaded (529)", "overloaded"), ("401 Unauthorized", "authentication"),
                           ("model_not_found", "model_unavailable"), ("contextWindowExceeded", "context_exhausted"),
                           ("app server disconnected", "process_exit"), ("connection refused", "transport"),
                           ("took 4290 ms and failed", None)):
            self.assertEqual(providers.error_kind(text), kind, text)

    def test_each_kind_has_an_action_and_limits_pause(self):
        for kind, _ in providers.ERROR_KINDS:
            self.assertEqual(fusion_plan.classify_failure(kind, kind in providers.LIMITED)["kind"], kind)
        self.assertEqual(fusion_plan.classify_failure("subscription_exhausted", True)["action"], "pause")
        self.assertEqual(fusion_plan.classify_failure(None, True)["action"], "pause")

    def test_breaker_reads_new_old_and_corrupt_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "p.until"
            self.assertEqual(fusion.read_breaker(path)["until"], 0)
            path.write_text("1234.5")
            self.assertEqual(fusion.read_breaker(path)["until"], 1234.5)
            path.write_text('{"until": 9, "kind": "overloaded", "failures": 2}')
            self.assertEqual(fusion.read_breaker(path)["failures"], 2)
            path.write_text("garbage")
            self.assertEqual(fusion.read_breaker(path)["until"], 0)


if __name__ == "__main__":
    unittest.main()
