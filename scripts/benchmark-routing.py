#!/usr/bin/env python3
"""Measure a controlled five-stage run against either revision. Use PYTHONPATH=src:tests."""
import json
import time
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from unittest.mock import patch
from autorouter.engine import Engine
from autorouter.memory import Memory
from test_system import Mock, checkpoint, decision

class Fixture(Mock):
    def __init__(self, event, timeout=900):
        super().__init__(event, timeout)
        self.classifications = self.executions = 0

    def turn(self, thread, *args, **kwargs):
        if thread == "classifier":
            self.classifications += 1
            time.sleep(.025)
            return json.dumps(dict(decision("luna"), estimated_risk="low"))
        self.executions += 1
        return json.dumps(dict(checkpoint("complete" if self.executions == 5 else "continue"),
                               next_stage="implementation"))

def measure():
    durations, classifications, latency = [], [], []
    for _ in range(25):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            memory = Memory(root / "notes", root / "memory.sqlite")
            instances = []
            def rpc(**options):
                instances.append(Fixture(**options))
                return instances[-1]
            engine = Engine({}, root, memory, rpc_factory=rpc)
            start = time.perf_counter()
            with patch("builtins.print"):
                result = engine.run("Complete the declared stage", root)
            durations.append((time.perf_counter()-start)*1000)
            classifications.append(instances[-1].classifications)
            latency.extend(r["classification_ms"] for r in result["history"]
                           if not r.get("classification_reused"))
            assert result["status"] == "complete"
            engine.store.db.close()
            memory.db.close()
    return {"successes": len(durations), "calls_per_task": sorted(set(classifications)),
            "task_p50_ms": round(median(durations), 3), "task_p95_ms": round(sorted(durations)[23], 3),
            "classifier_p50_ms": median(latency), "classifier_p95_ms": sorted(latency)[int(len(latency)*.95)-1]}

if __name__ == "__main__":
    print(json.dumps(measure(), indent=2))
