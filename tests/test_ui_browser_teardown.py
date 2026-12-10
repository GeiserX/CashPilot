"""The browser tests' teardown stops every server the demo wrapper started.

scripts/ui_demo_seed.py --serve starts two companion servers and stops them
itself on SIGTERM. When the wrapper does not exit in time, killing only the
wrapper left both companions running while the teardown removed their data
directories (PR #1253 review). The fallback kills the whole process group.
"""

from __future__ import annotations

import contextlib
import os
import signal
import subprocess
import sys
import time

import pytest

from tests.ui_browser import stop_server

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="process groups are POSIX")

# A wrapper that ignores SIGTERM, like one stuck in its own cleanup, with a
# companion that would outlive it. It prints the companion's pid.
_WRAPPER = r"""
import signal, subprocess, sys, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
child = subprocess.Popen([sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(600)"])
print(child.pid, flush=True)
time.sleep(600)
"""


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def test_a_wrapper_that_does_not_exit_takes_its_companions_with_it():
    proc = subprocess.Popen([sys.executable, "-c", _WRAPPER], stdout=subprocess.PIPE, start_new_session=True)
    companion = int(proc.stdout.readline())
    try:
        stop_server(proc, timeout=1)
        assert proc.returncode is not None
        deadline = time.monotonic() + 5
        while _alive(companion) and time.monotonic() < deadline:
            time.sleep(0.05)
        assert not _alive(companion), "a companion server outlived the teardown"
    finally:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(proc.pid, signal.SIGKILL)
        proc.stdout.close()
