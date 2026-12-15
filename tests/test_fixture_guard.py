import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"

# A harness that starts a detached grandchild (as the engine shim does) and then ends badly.
HARNESS = textwrap.dedent("""
    import subprocess, sys, time
    sys.path.insert(0, sys.argv[1])
    from fixture_guard import guarded
    with guarded(".velocity-guardtest-", sys.argv[2]) as work:
        inner = "import subprocess,sys; print(subprocess.Popen([sys.executable,'-c','import time; time.sleep(60)'], start_new_session=True, stdout=subprocess.DEVNULL).pid)"
        orphan = int(subprocess.check_output([sys.executable, "-c", inner], cwd=work))
        open(work + "/state", "w").write("x")
        print(work, orphan, flush=True)
        how = sys.argv[3]
        if how == "fail":
            raise AssertionError("boom")
        if how == "timeout":
            subprocess.run([sys.executable, "-c", "import time; time.sleep(60)"], timeout=.2)
        if how != "ok":
            time.sleep(60)
""")


def alive(pid):
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return False


class FixtureGuard(unittest.TestCase):
    def check(self, how, send=None):
        with tempfile.TemporaryDirectory() as parent:
            harness = subprocess.Popen([sys.executable, "-c", HARNESS, str(SCRIPTS), parent, how],
                                       stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            work, orphan = harness.stdout.readline().split()
            if send:
                harness.send_signal(send)
            harness.wait(timeout=30)
            harness.stdout.close()
            end = time.monotonic() + 20
            while (Path(work).exists() or alive(int(orphan))) and time.monotonic() < end:
                time.sleep(.05)
            self.assertFalse(alive(int(orphan)), f"{how}: process left running")
            self.assertEqual(os.listdir(parent), [], f"{how}: directory left behind")

    def test_success(self):
        self.check("ok")

    def test_failure(self):
        self.check("fail")

    def test_timeout(self):
        self.check("timeout")

    def test_interrupt(self):
        self.check("wait", signal.SIGINT)

    def test_terminate(self):
        self.check("wait", signal.SIGTERM)

    def test_killed_outright(self):
        self.check("wait", signal.SIGKILL)


if __name__ == "__main__":
    unittest.main()
