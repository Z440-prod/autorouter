import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from autorouter import learning, speed
from autorouter.telemetry import fields_from
from autorouter.memory import Memory


class PerformanceTests(unittest.TestCase):
    def test_speed_uses_budget_eligibility_tool_time_and_hysteresis(self):
        forecast = {"interactive": True, "residency_allowed": True, "allow_ultrafast": True,
                    "supported": ["fast", "ultrafast"], "remaining_budget": 1,
                    "model_seconds": {"standard": 10, "fast": 7, "ultrafast": 2},
                    "premium_upper_bound": {"fast": 1, "ultrafast": 2}, "tool_seconds": 0}
        self.assertEqual(speed.recommend(forecast)["tier"], "fast")
        for overrides in ({"residency_allowed": False}, {"tool_seconds": 30},
                          {"remaining_budget": 0}, {"rate_limited": True}, {"preference": "economy"}):
            self.assertEqual(speed.recommend(dict(forecast, **overrides))["tier"], "standard")
        self.assertEqual(speed.recommend(dict(forecast, remaining_budget=2))["tier"], "ultrafast")
        self.assertEqual(speed.recommend(dict(forecast, remaining_budget=2, allow_ultrafast=False))["tier"], "fast")
        self.assertEqual(speed.recommend(dict(forecast, minimum_gain=0.4))["tier"], "standard")
        self.assertEqual(speed.recommend(dict(forecast, minimum_gain=0.4, previous="fast"))["tier"], "fast")
        self.assertEqual(speed.recommend(dict(forecast, manual="standard"))["reason"], "manual")
        self.assertEqual(speed.recommend(dict(forecast, cache_loss_seconds={"fast": 3}))["tier"], "standard")
        self.assertEqual(speed.recommend(dict(forecast, remaining_budget=2,
                                             cache_loss_seconds={"ultrafast": 7}))["tier"], "fast")

    def test_native_usage_reports_recorded_timing_and_routing_reuse(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        session = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        turn = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
        directory = root / "sessions/2026/11/20"
        directory.mkdir(parents=True)
        rows = [
            ("turn_context", {"turn_id": turn, "model": "fixture", "effort": "low"}),
            ("response_item", {"type": "function_call", "name": "read_file"}),
            ("token_usage_record", {"turn_id": turn, "turn_token_usage": {"cached_input_tokens": 900}}),
            ("event_msg", {"type": "task_complete", "turn_id": turn, "duration_ms": 3800,
                           "time_to_first_token_ms": 920}),
        ]
        (directory / f"rollout-fixture-{session}.jsonl").write_text(
            "".join(json.dumps({"type": kind, "payload": payload}) + "\n" for kind, payload in rows)
        )
        routes = [fields_from(f"routing decision reused thread={session} turn={turn}"),
                  fields_from(f"routing applied at tool boundary turn={turn} classification_ms=1500")]
        with patch("autorouter.learning.codex_home", return_value=root), patch(
            "autorouter.learning.routing_events", return_value=routes
        ):
            metrics = learning.turn_metrics(session, turn)
        self.assertEqual(metrics["time_to_first_token_ms"], 920)
        self.assertEqual(metrics["outcome"], "completed")
        self.assertEqual(metrics["tool_calls"], 1)
        self.assertEqual(metrics["usage"]["cached_input_tokens"], 900)
        self.assertEqual(metrics["routing_performance"], {
            "applied_classifications": 1, "reused_decisions": 1,
            "classification_p50_ms": 1500, "classification_p95_ms": 1500,
        })

    def test_memory_readers_use_committed_snapshot_during_index_write(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        vault, db = root / "notes", root / "memory.db"
        writer, reader = Memory(vault, db), Memory(vault, db)
        for memory in (writer, reader):
            self.addCleanup(memory.db.close)
        first = vault / "First.md"
        first.write_text("Saturn existing")
        writer.reindex()
        writer.db.execute("UPDATE note_snapshot SET updated=0")
        writer.db.commit()

        second = vault / "Second.md"
        second.write_text("Jupiter new")
        writer.db.execute("BEGIN IMMEDIATE")
        reader.ensure_current()
        self.assertEqual(reader.search("Saturn")[0]["path"], "First.md")
        self.assertFalse(reader.search("Jupiter"))
        writer.db.rollback()
        first.rename(vault / "Renamed.md")
        writer.reindex()
        self.assertEqual(reader.search("Saturn")[0]["path"], "Renamed.md")
        self.assertEqual(reader.search("Jupiter")[0]["path"], "Second.md")
        second.write_text("Jupiter\npassword: fixture")
        self.assertFalse(reader.search("Jupiter"))
        second.unlink()
        self.assertEqual(writer.reindex()["notes"], 1)

    def test_file_event_batch_renames_deletes_and_never_returns_stale_secrets(self):
        from autorouter.memory_watch import batch, notifications

        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        vault = root / "notes"
        memory = Memory(vault, root / "memory.db")
        self.addCleanup(memory.db.close)
        note = vault / "First.md"
        note.write_text("platinum architecture")
        with notifications(memory) as (fd, watches):
            memory.reindex()
            memory.watcher_heartbeat()
            moved = vault / "Moved.md"
            note.rename(moved)
            changed = batch(fd, watches)
            self.assertEqual(changed, {Path("First.md"), Path("Moved.md")})
            with patch.object(memory, "directories", side_effect=AssertionError("scanned vault")):
                memory.reindex(paths=changed)
            self.assertEqual(memory.search("platinum")[0]["path"], "Moved.md")
            moved.write_text("platinum\npassword: fixture")
            self.assertFalse(memory.search("platinum"))
            memory.reindex(paths=batch(fd, watches))
            self.assertEqual(memory.status()["notes"], 0)
            moved.unlink()
            self.assertEqual(batch(fd, watches), {Path("Moved.md")})
