from pathlib import Path
import unittest

from autorouter.fusion import adaptive_phase
from autorouter.providers import ProviderError

BINARY = Path(__file__).parents[1] / "runtime/target/release/autorouter-runtime"


def status(used):
    efforts = [{"reasoningEffort": e, "description": e} for e in ("low", "medium", "high", "max")]
    return {"models": [{"model": m, "supportedReasoningEfforts": efforts}
                       for m in ("gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna")],
            "allowance": {"codex": [{"usedPercent": used}]}}


class NativeRouterBridge(unittest.TestCase):
    def test_unavailable_router_fails_closed(self):
        with self.assertRaises(ProviderError):
            adaptive_phase("/nonexistent/router", status(10), "task", "implementation", 0)

    @unittest.skipUnless(BINARY.is_file(), "build the runtime first")
    def test_built_router_chooses_by_phase_failure_and_reserve(self):
        def route(role, failures=0, used=10, objective="Add a parser flag"):
            return adaptive_phase(str(BINARY), status(used), objective, role, failures)[:2]

        self.assertEqual(route("implementation"), ("gpt-6.2-sol", "medium"))
        self.assertEqual(route("verification"), ("gpt-6-luna", "low"))
        self.assertEqual(route("implementation", failures=2), ("gpt-6.3-astra", "high"))
        self.assertEqual(route("implementation", used=95), ("gpt-6.1-terra", "medium"))


if __name__ == "__main__":
    unittest.main()
