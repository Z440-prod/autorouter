"""V5.4.2: messages that are not requests for work never schedule an agentic task."""
import importlib.util
import json
import os
import subprocess
import sys
import unittest

from test_fusion_v53 import ROOT, Base, FIXES, call, fixture

from autorouter import fusion_intent
from autorouter.fusion_tui import binary

try:
    import pyte
except ImportError:
    pyte = None

CASES = {
    "status": ["whats happening", "What's happening?", "what’s going on", "status", "any update?", "are you done yet",
               "is it still running?", "why is this taking so long, is it stuck?", "can you tell me what's happening",
               "show me the status", "check the progress", "so what are you doing now", "how far along are we"],
    "results": ["what were the results?", "did the tests pass", "why did it fail?", "what changed?",
                "how many tokens did that use", "show me the diff", "summarize the last task", "show me the errors"],
    "clarification": ["what do you mean?", "which one?", "how do I resume?", "I don't understand"],
    "conversation": ["hi", "hello there", "thanks!", "ok", "cool", "how are you"],
    "command": ["/status", "/restart abc"],
    "ambiguous": ["continue", "fix it", "do it again", "the parser", "hmm that is weird",
                  "is the importer thread safe?", "slug function", "can you fix it?"],
    "investigation": ["inspect the current repository and report blockers", "Explain the routing code",
                      "please review the authentication module", "run the tests and report the results",
                      "can you investigate why the build is slow?"],
    "engineering": ["Fix the failing importer", "Continue development", "can you add a --json flag to the CLI?",
                    "The importer crashes on empty files. Fix it and add a test.",
                    "Check why the build fails and make it pass", "Resume development of the compiler from its checkpoints",
                    "please implement retry handling for the status endpoint",
                    "fix the bug where the status command hangs",
                    "Inspect the repository, then implement the unresolved items.\n\nDo not modify the tests."],
}


class Classification(unittest.TestCase):
    def test_natural_language(self):
        for kind, texts in CASES.items():
            for text in texts:
                with self.subTest(text=text):
                    self.assertEqual(fusion_intent.classify(text), kind)


class Gate(Base):
    def cli(self, *args, data=None):
        path = self.work / "fixture.json"
        path.write_text(json.dumps(data or fixture(*[call("write_file", path=p, content=t) for p, t in FIXES.items()])))
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--quiet", "--provider", "mock",
                              "--mock", str(path), *args], cwd=self.app, env=self.env, capture_output=True, text=True)
        self.assertTrue(out.stdout, out.stderr)
        return json.loads(out.stdout)

    def service(self, *requests):
        lines = "".join(json.dumps({"id": i, **r}) + "\n" for i, r in enumerate(requests))
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_service"], input=lines, cwd=self.app,
                             env=self.env, capture_output=True, text=True, timeout=60)
        return {m["id"]: m for m in map(json.loads, out.stdout.splitlines()) if "id" in m}

    def count(self):
        return len(self.service({"op": "history"})[0]["data"])

    def test_questions_and_chat_create_no_task_and_answer_from_state(self):
        reply = self.bare("whats happening")
        self.assertIn("No task has run", reply["text"])
        self.assertEqual(self.count(), 0)
        task = self.cli("Continue development", data=fixture(blockers=["need the schema"]))
        for text, needle in (("whats happening", task["id"]), ("why did it fail?", "need the schema"),
                             ("thanks", ""), ("continue", "did not start a task")):
            reply = self.bare(text)
            self.assertIn(needle, reply["text"], text)
            self.assertNotIn("attempts", reply)
        self.assertEqual(self.count(), 1)

    def bare(self, *args):
        out = subprocess.run([sys.executable, "-m", "autorouter.fusion_cli", "run", "--quiet", *args], cwd=self.app,
                             env=self.env, capture_output=True, text=True, timeout=60)
        self.assertEqual(out.returncode, 0, out.stderr)
        return json.loads(out.stdout)

    def test_the_interface_backend_gates_before_scheduling_even_with_sticky_settings(self):
        replies = self.service({"op": "ask", "prompt": "whats happening"},
                               {"op": "run", "prompt": "whats happening", "files": ["ledger/money.py"],
                                "verify": ["true"]},
                               {"op": "ask", "prompt": "Fix the failing importer"},
                               {"op": "history"})
        self.assertEqual(replies[0]["data"]["reply"]["kind"], "status")
        self.assertFalse(replies[1]["data"]["started"])
        self.assertIsNone(replies[2]["data"]["reply"])
        self.assertEqual(replies[3]["data"], [])

    def test_a_stray_task_from_a_message_is_flagged_not_resumed(self):
        stray = self.cli("--task", "whats happening", data=fixture(blockers=["x"]))
        self.assertTrue(stray["attempts"])  # the explicit override still schedules
        self.assertIn("leave it unresumed", self.cli("status")["text"])

    def test_engineering_work_and_read_only_investigation_keep_their_capabilities(self):
        self.isolated()
        result = self.cli("Fix the unresolved ledger items", "--verify", "python3 -m unittest discover -s tests")
        self.assertEqual((result["status"], result["strategy"]), ("verified", "agentic"), result.get("error"))
        result = self.cli("Investigate the unresolved ledger items")
        self.assertTrue(result["read_only"])
        self.assertNotIn("implement", result["nodes"])


@unittest.skipUnless(pyte and binary(), "needs the built TUI and pyte")
class Terminal(Base):
    def test_a_status_question_typed_into_the_interface_schedules_nothing(self):
        spec = importlib.util.spec_from_file_location("capture", ROOT / "scripts/tui-capture.py")
        capture = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(capture)
        env = {"HOME": str(self.work), "PATH": os.environ["PATH"], "PYTHONPATH": str(ROOT / "src"),
               "TERM": "xterm-256color", "AUTOROUTER_HOME": str(self.work / "home"),
               "AUTOROUTER_BACKEND": f"{sys.executable} -m autorouter.fusion_service"}
        term = capture.Term([binary()], 140, 55, env=env, cwd=str(self.app))
        self.addCleanup(lambda: os.kill(term.pid, 9))
        term.pump(2.5)

        def say(text):
            term.send("/clear", 0.4)
            term.send(b"\r", 0.4)
            term.send(text, 0.4)
            term.send(b"\r", 3)
            return term.text()

        screen = say("whats happening")
        self.assertIn("No task has run", screen)
        self.assertIn("no task yet", screen)
        self.assertIn("did not start a task", say("continue"))
        # Answered by a local model when one happens to be listening, by fixed text otherwise.
        self.assertRegex(say("thanks"), "Local model · free|No provider call")
        self.assertIn("no task yet", term.text())


if __name__ == "__main__":
    unittest.main()
