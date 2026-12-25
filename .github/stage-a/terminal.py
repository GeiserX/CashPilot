"""A program in a real terminal, for what a person types and sees."""

from __future__ import annotations

import fcntl
import os
import pty
import re
import select
import signal
import subprocess
import termios
import time


class Terminal:
    """A real terminal with one program in it."""

    def __init__(self, *args: str, cwd: str | None = None, env: dict[str, str] | None = None) -> None:
        self.master, self.slave = pty.openpty()
        self.text = ""

        def own_terminal() -> None:
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.proc = subprocess.Popen(args, stdin=self.slave, stdout=self.slave, stderr=self.slave, preexec_fn=own_terminal, cwd=cwd, env={**os.environ, "TERM": "xterm", **(env or {})})

    def read(self, seconds: float) -> str:
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            if not select.select([self.master], [], [], left)[0]:
                break
            try:
                self.text += os.read(self.master, 65536).decode("utf-8", "replace")
            except OSError:  # Linux: the last program in the terminal has ended
                break
            end = min(end, time.monotonic() + 0.3)
        return self.text

    def expect(self, pattern: str, seconds: float) -> None:
        end = time.monotonic() + seconds
        while not re.search(pattern, self.text):
            if time.monotonic() > end:
                raise TimeoutError(f"no {pattern!r} in the terminal: {self.text[-300:]!r}")
            self.read(0.5)

    def type(self, text: str) -> None:
        os.write(self.master, text.encode())

    def finish(self, seconds: float) -> int:
        end = time.monotonic() + seconds
        while self.proc.poll() is None:
            if time.monotonic() > end:
                os.killpg(self.proc.pid, signal.SIGKILL)
                raise TimeoutError(f"still running after {seconds} s: {self.text[-300:]!r}")
            self.read(0.2)
        self.read(0.3)
        return self.proc.returncode

    def programs(self) -> str:
        """Every program of this terminal and its children: state, what it waits on, its place in the terminal."""
        rows = [line.split(None, 8) for line in subprocess.run(["ps", "-eo", "pid,ppid,sid,pgid,tpgid,stat,wchan:22,etimes,args"], text=True, capture_output=True).stdout.splitlines()[1:]]
        ours = {r[0] for r in rows if r[2] == str(self.proc.pid)}
        for _ in range(5):
            ours |= {r[0] for r in rows if r[1] in ours}
        return "\n".join("    " + " ".join(r)[:200] for r in rows if r[0] in ours)

    def kill(self) -> None:
        for line in self.programs().splitlines():
            try:
                os.kill(int(line.split()[0]), signal.SIGKILL)
            except ProcessLookupError:
                pass
        self.proc.wait(10)
