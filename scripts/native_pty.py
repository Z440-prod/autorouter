"""Drive the native Codex terminal and fail on unexpected hook errors."""

from contextlib import contextmanager
import io
import os
import re
import time

import pexpect

ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
HOOK_ERROR = re.compile(r"Hook\s*failed|hook\s+(?:exited with code|timed out|execution failed)", re.I)


def terminal_text(buffer):
    return ANSI.sub("", buffer)


def check_hooks(buffer):
    match = HOOK_ERROR.search(terminal_text(buffer))
    if match:
        raise AssertionError(f"Unexpected hook failure: {match.group()}")


class Terminal:
    def __init__(self, process, transcript):
        self.process = process
        self.transcript = transcript

    def wait(self, pattern, timeout=30, *, seen=False):
        check_hooks(self.transcript.getvalue())
        if seen and re.search(pattern, self.transcript.getvalue()):
            return
        terminal_queries = ["\x1b\\[6n", "\x1b\\[c"]
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            match = self.process.expect([pattern, HOOK_ERROR, *terminal_queries, pexpect.EOF, pexpect.TIMEOUT],
                                        timeout=max(.01, deadline - time.monotonic()))
            check_hooks(self.transcript.getvalue())
            if match == 0 or (match == 4 and pattern is pexpect.EOF):
                return
            if match == 2:
                self.process.send("\x1b[1;1R")
            elif match == 3:
                self.process.send("\x1b[?1;2c")
            else:
                break
        screen = terminal_text(self.transcript.getvalue())
        raise AssertionError(f"Terminal did not reach {pattern!r}\n{screen[-2500:]}")

    def submit(self, text):
        if text.startswith("/"):
            self.process.send(text)
        else:
            self.process.send(f"\x1b[200~{text}\x1b[201~")
        self.process.send("\r")

    def exit(self):
        self.submit("/exit")
        self.wait(pexpect.EOF)
        self.process.close()
        assert self.process.exitstatus == 0, (self.process.exitstatus, self.process.signalstatus)


@contextmanager
def terminal(executable, args, cwd, env, log=None):
    transcript = io.StringIO()
    process = pexpect.spawn(str(executable), args, cwd=str(cwd),
                            env={**env, "TERM": "xterm-256color"}, encoding="utf-8",
                            codec_errors="replace", dimensions=(40, 140))
    process.logfile_read = transcript
    try:
        yield Terminal(process, transcript)
    finally:
        process.close(force=True)
        if log is not None:
            log.write_text(transcript.getvalue(), encoding="utf-8")
        check_hooks(transcript.getvalue())


if __name__ == "__main__":
    for screen in ("Hook failed", "Hook\x1b[1m failed", "Hookfailed", "hook exited with code 127"):
        try:
            check_hooks(screen)
        except AssertionError:
            continue
        raise AssertionError(f"Missed failure {screen!r}")
    check_hooks("\x1b[32mHook completed")
