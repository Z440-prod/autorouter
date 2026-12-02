import io
import json
import os
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

from autorouter import learning, pulse, speed
from autorouter.telemetry import fields_from
from autorouter.memory import Memory
from autorouter.state import TaskStore


class PerformanceTests(unittest.TestCase):
    def test_progress_cli_uses_local_checkpoints_and_successful_stage_history(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        store = TaskStore(root / "tasks.sqlite")
        self.addCleanup(store.db.close)
        route = {"model": "test-model", "effort": "low", "speed": "standard",
                 "decision": {"task_type": "engineering", "stage": "verification"},
                 "started_at": time.time()}
        for i in range(5):
            store.save({"id": f"done-{i}", "status": "complete",
                        "history": [dict(route, execution_ms=20_000 + i * 1000)]}, "checkpoint", {})
        store.save({"id": "failed", "status": "blocked",
                    "history": [dict(route, execution_ms=500)]}, "checkpoint", {})
        task = {"id": "active", "status": "executing", "history": [route],
                "checkpoints": [{"completed_operations": ["Edit"], "pending_operations": ["Test"]},
                                {"pending_operations": ["Test", "Verify package"]}]}
        store.save(task, "route", {})
        store.save(task, "item/completed", {"item": {"type": "fileChange", "id": "receipt",
                                                       "status": "completed"}})
        out = io.StringIO()
        with patch.dict(os.environ, {"AUTOROUTER_HOME": str(root)}), patch("sys.stdout", out), patch(
            "socket.socket", side_effect=AssertionError("Pulse must never call a provider")
        ):
            pulse.main(["--task", "active", "--json"])
        result = json.loads(out.getvalue())
        self.assertEqual(result["percentage"], 43)
        self.assertTrue(result["scope_changed"])
        self.assertEqual(result["eta_state"], "estimated")
        self.assertGreaterEqual(result["eta"]["median_seconds"], 21)
        self.assertLessEqual(len(pulse.format_snapshot(result, 20)), 20)
        self.assertIn("standard", pulse.format_snapshot(dict(result, scope_changed=False), 78))
        for status in ("blocked", "paused", "cancelled"):
            self.assertIsNone(pulse.snapshot(dict(task, status=status), [20] * 5)["eta"])
        self.assertEqual(pulse.snapshot(task, [20] * 4, {"edit": 1})["eta_state"], "calculating")
        self.assertIsNone(pulse.snapshot({"id": "unscoped"})["percentage"])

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

class PulseLifecycleTests(unittest.TestCase):
    def test_native_snapshot_and_watch_are_local_and_read_only(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        thread = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        turn = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
        live = root / "pulse/live"
        live.mkdir(parents=True)
        snapshot = {
            "task": turn, "thread": thread, "status": "Working", "stage": "Testing",
            "percentage": 33, "scope_changed": False, "milestones": [],
            "eta": {"range_seconds": [30, 52]}, "eta_state": "estimated",
        }
        (live / (thread + ".json")).write_text(json.dumps(snapshot))
        with patch("socket.socket", side_effect=AssertionError("Pulse network access")), patch(
            "subprocess.Popen", side_effect=AssertionError("Pulse started a provider")
        ):
            self.assertEqual(pulse.local_snapshot(root, turn), snapshot)
            self.assertEqual(pulse.local_snapshot(root, thread), snapshot)
            self.assertIn("ETA 30-52s", pulse.format_snapshot(snapshot))
            self.assertIsNone(pulse.local_snapshot(root, "../tasks.sqlite"))
            out = io.StringIO()
            with patch.dict(os.environ, {"AUTOROUTER_HOME": str(root)}), patch(
                "sys.stdout", out
            ), patch("autorouter.pulse.time.sleep", side_effect=[None, KeyboardInterrupt]):
                pulse.main(["--task", turn, "--watch", "--json"])
            self.assertEqual(json.loads(out.getvalue()), snapshot)

    def test_passing_a_different_test_does_not_clear_a_failed_verification(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        store = TaskStore(root / "tasks.sqlite")
        self.addCleanup(store.db.close)
        task = {"id": "active", "thread": "fixture"}
        for index, (command, exit_code) in enumerate(
            (("pytest failed.py", 1), ("pytest other.py", 0), ("pytest failed.py", 0))
        ):
            item = {"id": str(index), "type": "commandExecution", "command": command,
                    "status": "completed" if exit_code == 0 else "failed", "exitCode": exit_code}
            store.save(task, "item/completed", {"threadId": "fixture", "item": item})
            self.assertEqual(pulse.observed_receipts(store.db, task)["test"], 2 if index == 2 else 0)

    def test_host_hook_requires_workspace_opt_in_and_drops_content(self):
        from autorouter.pulse_hosts import observe
        from autorouter.universal import workspace_dir

        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        with patch.dict(os.environ, {"AUTOROUTER_HOME": str(root / "state")}), patch(
            "socket.socket", side_effect=AssertionError("Pulse network access")
        ):
            events = {"session_id": "fixture", "cwd": str(root), "hook_event_name": "PreToolUse",
                      "tool_input": {"command": "PASSWORD=secret"}}
            self.assertIsNone(observe("claude-code", events))
            self.assertIsNone(pulse.local_snapshot(root / "state"))
            config = workspace_dir(root)
            config.mkdir(parents=True)
            (config / "profile.json").write_text(json.dumps(
                {"schema": 1, "root": str(root), "hosts": ["claude-code"]}
            ))
            observe("claude-code", events)
            snapshot = pulse.local_snapshot(root / "state")
            self.assertEqual(snapshot["status"], "Running tools")
            self.assertNotIn("PASSWORD", json.dumps(snapshot))
            self.assertIn("Running tools", observe("claude-code", events, status_line=True))

    @unittest.skipUnless(__import__("sys").platform == "linux", "inotify requires Linux")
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
