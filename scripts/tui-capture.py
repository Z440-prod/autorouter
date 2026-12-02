#!/usr/bin/env python3
"""Drive a terminal application in a real PTY and render its screen with a terminal emulator (pyte).

Used for visual validation of the Fusion TUI: it spawns the program at a given size, feeds keystrokes,
bracketed pastes and resizes, and writes plain-text screen captures. Requires `pyte` (not a runtime dependency).
"""
import fcntl, os, pty, select, signal, struct, sys, termios, time
import pyte

class Term:
    def __init__(self, argv, cols=120, rows=40, env=None, cwd=None):
        self.cols, self.rows = cols, rows
        self.screen = pyte.Screen(cols, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()
        pid, fd = pty.fork()
        if pid == 0:
            if cwd:
                os.chdir(cwd)
            e = dict(os.environ if env is None else env); e.setdefault("TERM", "xterm-256color")
            os.execvpe(argv[0], argv, e)
        self.pid, self.fd = pid, fd
        self._size(cols, rows)
        self.status = None

    def _size(self, cols, rows):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def pump(self, seconds=0.3):
        end = time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([self.fd], [], [], 0.05)
            if r:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    return False
                if not data:
                    return False
                self.raw += data
                self.stream.feed(data)
        return True

    def send(self, data, wait=0.25):
        data = data if isinstance(data, bytes) else data.encode()
        while data:  # a PTY accepts only a few KB at a time; keep draining output while writing
            _, w, _ = select.select([], [self.fd], [], 0.05)
            if w:
                data = data[os.write(self.fd, data[:1024]):]
            self.pump(0.01)
        self.pump(wait)

    def paste(self, text, wait=0.4):
        self.send(b"\x1b[200~" + text.encode() + b"\x1b[201~", wait)

    def resize(self, cols, rows, wait=0.5):
        self.cols, self.rows = cols, rows
        self.screen.resize(rows, cols)
        self._size(cols, rows)
        os.kill(self.pid, signal.SIGWINCH)
        self.pump(wait)

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def styled_cells(self):
        colors = set(); n = 0
        for row in self.screen.buffer.values():
            for ch in row.values():
                if ch.data.strip() and ch.fg != "default":
                    n += 1; colors.add(ch.fg)
        return n, sorted(colors)

    def wait_for(self, needle, timeout=15):
        end = time.time() + timeout
        while time.time() < end:
            self.pump(0.2)
            if needle in self.text():
                return True
        return False

    def alive(self):
        try:
            pid, st = os.waitpid(self.pid, os.WNOHANG)
        except ChildProcessError:
            return False
        if pid:
            self.status = st
            return False
        return True

    def close(self):
        if self.alive():
            os.kill(self.pid, signal.SIGKILL)
            try: os.waitpid(self.pid, 0)
            except ChildProcessError: pass
        try: os.close(self.fd)
        except OSError: pass

def save(path, term, title):
    from pathlib import Path
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    n, colors = term.styled_cells()
    with open(path, "w") as f:
        f.write(f"# {title}\n# terminal {term.cols}x{term.rows} · coloured cells {n} · distinct colours {len(colors)}\n")
        f.write("┌" + "─" * term.cols + "┐\n")
        for line in term.screen.display:
            f.write("│" + line.ljust(term.cols) + "│\n")
        f.write("└" + "─" * term.cols + "┘\n")
