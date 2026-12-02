"""Launch the real Rust TUI in a PTY (empty HOME: no provider contact, no inference)."""
import fcntl, os, pty, select, signal, struct, subprocess, sys, tempfile, termios, time, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
from autorouter.fusion_tui import binary  # noqa: E402

try:
    import pyte
except ImportError:  # optional: richer screen assertions
    pyte = None


def spawn(cols=100, rows=30):
    home = tempfile.mkdtemp()
    repo = Path(home) / "repo"
    repo.mkdir()
    for cmd in (["init", "-q"], ["-c", "user.email=a@b.c", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "x"]):
        subprocess.run(["git", *cmd], cwd=repo, check=True, capture_output=True)
    env = {"HOME": home, "PATH": os.environ["PATH"], "PYTHONPATH": str(ROOT / "src"), "TERM": "xterm-256color",
           "AUTOROUTER_HOME": home + "/state", "AUTOROUTER_BACKEND": f"{sys.executable} -m autorouter.fusion_service"}
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(repo)
        os.execve(binary(), [binary()], env)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    return pid, fd


def drain(fd, seconds, screen=None):
    out, end = b"", time.time() + seconds
    while time.time() < end:
        if select.select([fd], [], [], 0.05)[0]:
            try:
                data = os.read(fd, 65536)
            except OSError:
                break
            out += data
            if screen is not None:
                screen[0].feed(data)
    return out


@unittest.skipUnless(binary(), "build the TUI first: cargo build --release --manifest-path tui/Cargo.toml")
class TuiPtyTests(unittest.TestCase):
    def test_start_paste_resize_and_clean_exit(self):
        pid, fd = spawn()
        self.addCleanup(lambda: os.close(fd))
        screen = None
        if pyte:
            screen = [pyte.ByteStream(pyte.Screen(100, 30))]
        raw = drain(fd, 3, screen)
        self.assertIn(b"AutoRouter Fusion", raw)
        self.assertIn(b"\x1b[?1049h", raw)                    # full-screen alternate buffer
        self.assertIn(b"\x1b[?2004h", raw)                    # bracketed paste enabled
        os.write(fd, b"\x1b[200~line one\nline two\nline three\x1b[201~")
        raw = drain(fd, 0.8, screen)
        self.assertNotIn(b"working", raw)                     # a multiline paste never submits
        self.assertIn(b"3 lines", raw)
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        os.kill(pid, signal.SIGWINCH)
        raw = drain(fd, 0.8, screen)
        self.assertTrue(raw)                                  # redraws after resize
        if screen:
            text = "\n".join(screen[0].screen.display) if hasattr(screen[0], "screen") else ""
        os.write(fd, b"\x03")                                 # Ctrl+C clears the draft
        drain(fd, 0.4, screen)
        os.write(fd, b"\x04")                                 # Ctrl+D exits on an empty composer
        drain(fd, 1.5, screen)
        done, status = os.waitpid(pid, os.WNOHANG)
        if not done:
            os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
            self.fail("TUI did not exit")
        self.assertEqual(os.WEXITSTATUS(status), 0)

    def test_help_overlay_and_commands(self):
        if pyte is None:
            self.skipTest("pyte is required to read the rendered screen")
        pid, fd = spawn()
        self.addCleanup(lambda: os.close(fd))
        scr = pyte.Screen(100, 30)
        stream = [pyte.ByteStream(scr)]
        drain(fd, 2.5, stream)
        os.write(fd, b"\x1bOP")
        drain(fd, 0.8, stream)
        seen = "\n".join(scr.display)
        for _ in range(8):                                    # the list is scrollable at small sizes
            os.write(fd, b"\x1b[6~")
            drain(fd, 0.3, stream)
            seen += "\n".join(scr.display)
        for word in ("/model", "/effort", "/mode", "/providers", "/agents", "/memory", "/tasks", "/diff", "/usage",
                     "/resume", "/help", "/interrupt", "/local", "/handoff", "/quit"):
            self.assertIn(word, seen)
        os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)

    def test_launcher_falls_back_when_binary_missing(self):
        env = {**os.environ, "AUTOROUTER_TUI": "/nonexistent", "PYTHONPATH": str(ROOT / "src")}
        code = ("import os;os.environ['AUTOROUTER_TUI']='/nonexistent';"
                "from autorouter import fusion_tui as t;t.binary=lambda: None;print(t.launch())")
        out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env)
        self.assertEqual(out.stdout.strip(), "None")


if __name__ == "__main__":
    unittest.main()
