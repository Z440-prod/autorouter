"""Drive the real entry point through a pseudo-terminal with an empty HOME (no providers, no inference)."""
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest

SRC = str(Path(__file__).resolve().parents[1] / "src")


def controlling_tty():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def session(lines, rows=24, cols=80, resize=None, timeout=40):
    with tempfile.TemporaryDirectory() as home:
        env = {"HOME": home, "PATH": "/usr/bin:/bin", "PYTHONPATH": SRC, "TERM": "xterm", "AUTOROUTER_START": "classic"}
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        proc = subprocess.Popen([sys.executable, "-m", "autorouter.native"], stdin=slave, stdout=slave,
                                stderr=slave, env=env, cwd=home, close_fds=True, preexec_fn=controlling_tty)
        os.close(slave)
        out, pending, end = b"", list(lines), time.monotonic() + timeout
        while proc.poll() is None and time.monotonic() < end:
            ready, _, _ = select.select([master], [], [], 0.2)
            if ready:
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                out += chunk
                if pending and b"task>" in out[-40:]:
                    if resize and len(pending) == len(lines):
                        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", *resize, 0, 0))
                    os.write(master, pending.pop(0).encode() + b"\n")
        if proc.poll() is None:
            proc.kill()
        os.close(master)
        return proc.wait(), out.decode(errors="replace")


class StartScreenTests(unittest.TestCase):
    def test_start_screen_reports_providers_and_exits(self):
        code, text = session(["/quit"])
        self.assertEqual(code, 0, text)
        for word in ("AutoRouter Fusion", "openai", "anthropic", "local", "isolation", "modes", "task>"):
            self.assertIn(word, text)
        self.assertIn("native Claude Code only", text) if "Claude Code not found" not in text else None

    def test_commands_change_mode_and_resize_is_survived(self):
        code, text = session(["/mode eco", "/provider mock", "/bogus", "/quit"], resize=(10, 40))
        self.assertEqual(code, 0, text)
        self.assertIn("[eco] task>", text)
        self.assertIn("[eco/mock] task>", text)
        self.assertIn("Unknown command", text)

    def test_task_outside_a_repository_fails_with_a_message_not_a_traceback(self):
        code, text = session(["inspect the code", "/quit"])
        self.assertEqual(code, 0, text)
        self.assertNotIn("Traceback", text)
        self.assertIn("task>", text)

    def test_interrupt_at_the_prompt_exits_cleanly(self):
        code, text = session(["\x03"])
        self.assertEqual(code, 0, text)
        self.assertNotIn("Traceback", text)


if __name__ == "__main__":
    unittest.main()
