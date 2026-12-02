import json
from pathlib import Path
import tempfile
import unittest

from autorouter.engine import Engine
from autorouter.memory import Memory
from test_system import Mock, checkpoint, decision


class RepeatedStage(Mock):
    def __init__(self, event, timeout=900):
        super().__init__(event, timeout)
        self.classifications = self.stages = 0

    def turn(self, thread, model, effort, prompt, schema, disabled_plugins=None, images=None):
        if thread == "classifier":
            self.classifications += 1
            return json.dumps(dict(decision("luna"), estimated_risk="low"))
        self.stages += 1
        result = checkpoint("complete" if self.stages == 5 else "continue")
        return json.dumps(dict(result, next_stage="implementation"))


class ObservedChange(RepeatedStage):
    def turn(self, thread, *args, **kwargs):
        result = super().turn(thread, *args, **kwargs)
        if thread != "classifier":
            self.event({"method": "item/completed", "params": {
                "item": {"type": "fileChange", "status": "completed"},
            }})
        return result


class RoutingReuseTests(unittest.TestCase):
    def execute(self, fixture):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        memory = Memory(root / "vault", root / "memory.sqlite")
        self.addCleanup(memory.db.close)
        uses = []
        def rpc(**options):
            instance = fixture(**options)
            uses.append(instance)
            return instance

        engine = Engine({}, root, memory, rpc_factory=rpc)
        self.addCleanup(engine.store.db.close)
        result = engine.run("Complete the declared stage", root)
        self.assertEqual(result["status"], "complete")
        return uses[0].classifications, [r["classification_reused"] for r in result["history"]]

    def test_reuse_is_bounded_and_saves_two_calls_in_five_stages(self):
        self.assertEqual(self.execute(RepeatedStage), (3, [False, False, True, False, True]))

    def test_new_file_evidence_forces_reclassification(self):
        self.assertEqual(self.execute(ObservedChange), (5, [False] * 5))
