"""A temporary test directory that cannot outlive its test.

A guard process waits on a pipe held by the test. When the test ends for any reason
(success, failure, timeout, Ctrl-C, SIGTERM or SIGKILL) the pipe closes, and the guard
stops every process the test started, including reparented ones, then removes the
directory. Processes are recognised by an inherited marker, or by running inside the
directory, so nothing the test did not start is touched.
"""
import contextlib
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid

MARKER = "VELOCITY_TEST_RUN"


@contextlib.contextmanager
def guarded(prefix, parent=None):
    work = Path(tempfile.mkdtemp(prefix=prefix, dir=parent or Path.home()))
    token = uuid.uuid4().hex
    read, write = os.pipe()  # not inheritable: only this process holds the write end
    guard = subprocess.Popen([sys.executable, __file__, token, str(work)], stdin=read,
                             start_new_session=True)
    os.close(read)
    before = os.environ.get(MARKER)
    os.environ[MARKER] = token  # inherited by everything started from here
    try:
        yield str(work)
    finally:
        if before is None:
            del os.environ[MARKER]
        else:
            os.environ[MARKER] = before
        os.close(write)
        guard.wait(timeout=60)


def started(token, work):
    """This user's live processes that belong to the test."""
    mark, inside = f"{MARKER}={token}".encode(), str(work) + os.sep
    found = []
    for proc in Path("/proc").glob("[0-9]*"):
        pid = int(proc.name)
        if pid == os.getpid():
            continue
        try:
            if proc.stat().st_uid != os.getuid() or proc.joinpath("stat").read_text().rsplit(")", 1)[1].split()[0] == "Z":
                continue
            if mark in proc.joinpath("environ").read_bytes().split(b"\0") \
                    or (os.readlink(proc / "cwd") + os.sep).startswith(inside):
                found.append(pid)
        except OSError:
            continue
    return found


def sweep(token, work):
    for sent, patience in ((signal.SIGTERM, 3), (signal.SIGKILL, 10)):
        end = time.monotonic() + patience
        while (alive := started(token, work)) and time.monotonic() < end:
            for pid in alive:
                with contextlib.suppress(OSError):
                    os.kill(pid, sent)
            time.sleep(.05)

    def unlock(function, path, _):
        with contextlib.suppress(OSError):
            os.chmod(os.path.dirname(path), 0o700)
            function(path)

    shutil.rmtree(work, onerror=unlock)


if __name__ == "__main__":
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    sys.stdin.buffer.read()
    sweep(sys.argv[1], Path(sys.argv[2]))
