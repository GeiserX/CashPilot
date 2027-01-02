#!/usr/bin/env python3
"""Look into a browser from the dashboard, through a real worker, socket proxy, Docker and relay.

    tests/e2e/fleet_viewer.py <folder with the Linux programs> [--break silent-relay]

The page's WebSocket goes to the server, from there to the worker, and from there through the
socket proxy into the container as one `docker exec` of `cashpilot-vnc-stdio`. That program is the
real one. The display behind it is a few lines of Perl: it sends a picture and repeats every key,
so bytes really cross in both directions. A handshake alone proves nothing here.

It goes that way twice: to a worker beside the server over the Compose network, and to the same
worker after it was paired, over pinned TLS.

A browser without a proven fence may not run, and a build without a release has no Chrome image.
So the container is made here, and the worker stops it at its next look, 30 seconds after the last
one. That is part of the check: the open viewer has to close with it. To know when the worker
looked, a second container is there first, a browser that no worker has a record of.

With --break the relay accepts and says nothing, so the check must end red. For a look by hand.

Exit 0: every step passed. Exit 1: the last lines say which step failed and why.
fleet_stack.py says what it needs, and `cashpilot-vnc-stdio` has to be in the folder too. It takes
about 4 minutes.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from fleet_stack import IMAGES, Failed, Page, Stack, docker, run, wait

RELAY = "cashpilot-vnc-stdio"
BROWSER, DECOY, PROXY = "cashpilot-browser-default", "cashpilot-browser-decoy", "cashpilot-socket-proxy"
GREETING = b"RFB 003.008\n"
# Much more than any buffer on the way holds, and every part of it is different.
NUMBERS = 800_000
PICTURE = GREETING + struct.pack(f">{NUMBERS}I", *range(NUMBERS))
# The relay ends after 15 seconds without a word from the server.
SILENCE = 17
WAITING = "trap 'exit 0' TERM; while :; do sleep 1; done"
DISPLAY = r"""
    use Socket; $| = 1; $SIG{CHLD} = "IGNORE"; $SIG{PIPE} = "IGNORE"; $SIG{TERM} = sub { exit 0 };
    socket(my $door, PF_UNIX, SOCK_STREAM, 0) or die "socket: $!";
    bind($door, sockaddr_un("/run/cashpilot/vnc/display.sock")) or die "bind: $!";
    listen($door, 8) or die "listen: $!";
    sub all { my ($to, $o) = ($_[0], 0); while ($o < length $_[1]) { $o += syswrite($to, $_[1], 65536, $o) // last } }
    print "ready\n";
    while (1) {
        accept(my $viewer, $door) or next;
        next if fork;
        print "open\n";
        all($viewer, "RFB 003.008\n" . pack("N*", 0 .. $ARGV[0] - 1));
        while (sysread($viewer, my $keys, 65536)) { all($viewer, $keys) }
        print "closed\n";
        exit 0;
    }"""


def step(what: str, passed: object, why: str = "") -> None:
    """Print one line, and end the check when the step failed."""
    if not passed:
        raise Failed(f"{what}{f' ({why})' if why else ''}")
    print(f"{time.monotonic() - STARTED:6.0f}s ok  {what}", flush=True)


def log(name: str) -> str:
    command = ["docker", "logs", name]
    return subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout


class Socket:
    """The WebSocket of a page. Only binary messages count; pings are answered."""

    def __init__(self, port: int, path: str, headers: dict[str, str]):
        self.tcp = socket.create_connection(("127.0.0.1", port), timeout=20)
        self.waiting, self.data, self.closed = b"", b"", False
        words = {
            "Host": f"127.0.0.1:{port}",
            "Connection": "Upgrade",
            "Upgrade": "websocket",
            "Sec-WebSocket-Version": "13",
            "Sec-WebSocket-Key": base64.b64encode(os.urandom(16)).decode(),
        }
        lines = "".join(f"{name}: {value}\r\n" for name, value in (words | headers).items())
        self.tcp.sendall(f"GET {path} HTTP/1.1\r\n{lines}\r\n".encode())
        while b"\r\n\r\n" not in self.waiting:
            more = self.tcp.recv(65536)
            if not more:
                break
            self.waiting += more
        head, _, self.waiting = self.waiting.partition(b"\r\n\r\n")
        if not head.startswith(b"HTTP/1.1 101"):
            raise Failed(f"the page got no WebSocket: {head.decode(errors='replace')[:300]} {self.waiting[:300]}")

    def _frame(self) -> tuple[int, bytes] | None:
        """Take one whole frame out of what has come, if there is one."""
        have = self.waiting
        if len(have) < 2:
            return None
        size, start = have[1] & 127, 2
        if size > 125:
            start = 4 if size == 126 else 10
            if len(have) < start:
                return None
            size = int.from_bytes(have[2:start], "big")
        if len(have) < start + size:
            return None
        self.waiting = have[start + size :]
        return have[0] & 15, have[start : start + size]

    def send(self, data: bytes, kind: int = 2) -> None:
        mask = os.urandom(4)
        masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(data))
        self.tcp.sendall(bytes([128 | kind, 128 | len(data)]) + mask + masked)

    def listen(self, seconds: float, until=lambda: False) -> None:
        """Take what comes until `until` is true, the other side closes, or the time is over."""
        end = time.monotonic() + seconds
        while not self.closed and not until() and time.monotonic() < end:
            frame = self._frame()
            if frame is None:
                self.tcp.settimeout(max(0.05, end - time.monotonic()))
                try:
                    more = self.tcp.recv(1 << 20)
                except TimeoutError:
                    return
                except OSError:
                    more = b""
                self.closed = not more
                self.waiting += more
            elif frame[0] == 8:
                self.closed = True
            elif frame[0] == 9:
                self.send(frame[1], 10)
            elif frame[0] in (0, 2):
                self.data += frame[1]

    def exchange(self, keys: bytes) -> bool:
        """Send keys. They have to come back from the display, and nothing else."""
        self.data = b""
        self.send(keys)
        self.listen(10, lambda: len(self.data) >= len(keys))
        return self.data == keys


class Viewer:
    def __init__(self, stack: Stack, silent: bool):
        self.stack = stack
        self.page = self.visitor()
        self.relay = stack.programs / RELAY
        if not self.relay.is_file():
            raise Failed(f"{stack.programs} has no {RELAY}")
        self.silent = silent

    def visitor(self) -> Page:
        """A browser window on the dashboard, signed in by nobody. The server asks where a request is from."""
        page = Page(self.stack.ui)
        page.opener.addheaders = [("Origin", self.stack.ui)]
        return page

    def containers(self) -> None:
        """A browser with the real relay, and one without a record. Neither runs yet."""
        for name in (BROWSER, DECOY):
            if name in docker("ps", "--all", "--format", "{{.Names}}").split():
                raise Failed(f"this Docker host already has a container {name}; use a throwaway host")
            marks = ("managed=true", "deployed-by=worker", f"browser={name.removeprefix('cashpilot-browser-')}")
            options = [word for mark in marks for word in ("--label", f"cashpilot.{mark}")]
            options += ["--user", "1000:1000", "--network", "none", "--memory", "96m", "--no-healthcheck"]
            options += ["--tmpfs", "/run/cashpilot/vnc:uid=1000,gid=1000,mode=0700"]
            what = ("perl", IMAGES["worker"], "-e", DISPLAY, NUMBERS)
            if name == DECOY:
                what = ("sh", IMAGES["worker"], "-c", WAITING)
            self.stack.extra.append(name)
            docker("create", "--name", name, *options, "--entrypoint", *what)
        with tempfile.TemporaryDirectory() as folder:
            relay = Path(folder, RELAY)
            relay.write_bytes(b"#!/bin/sh\nexec sleep 60\n" if self.silent else self.relay.read_bytes())
            relay.chmod(0o755)
            docker("cp", relay, f"{BROWSER}:/usr/local/bin/{RELAY}")

    def running(self, name: str) -> bool:
        return docker("inspect", name, "--format", "{{.State.Running}}").strip() == "true"

    def ticket(self, page: Page | None = None) -> tuple[int, str]:
        return (page or self.page).post(f"{self.path}-ticket", {})

    def open(self) -> Socket:
        """What the page does: ask for a ticket, and open the WebSocket with it."""
        code, text = self.ticket()
        if code != 200:
            raise Failed(f"the page got no ticket: {code} {text[:300]}")
        cookies = next(h.cookiejar for h in self.page.opener.handlers if hasattr(h, "cookiejar"))
        headers = {"Cookie": "; ".join(f"{one.name}={one.value}" for one in cookies), "Origin": self.stack.ui}
        return Socket(self.stack.port, f"{self.path}?ticket={json.loads(text)['ticket']}", headers)

    def count(self, word: str) -> int:
        return log(BROWSER).split().count(word)

    def see(self, when: str) -> Socket:
        viewer = self.open()
        viewer.listen(30, lambda: len(viewer.data) >= len(PICTURE))
        same = viewer.data == PICTURE
        step(f"{when}: a picture of {len(PICTURE)} bytes arrives whole", same, f"{len(viewer.data)} bytes came")
        every = bytes(range(125))
        step(f"{when}: keys reach the display", viewer.exchange(b"\4\1\0\0\0\0\0a") and viewer.exchange(every))
        return viewer

    def look(self, when: str) -> None:
        """One whole visit, between two looks of the worker."""
        saved = json.dumps({"default": {"name": "Browser", "running": True}})
        self.stack.inside(1, "rm", "-f", "/data/desktops.json")
        docker("start", DECOY)
        step(f"{when}: a browser without a record is stopped", wait(lambda: not self.running(DECOY), 75))
        looked = time.monotonic()
        write = 'umask 077; printf %s "$1" >/data/desktops.json; chown 1000:0 /data/desktops.json'
        self.stack.inside(1, "sh", "-c", write, "-", saved)
        opened, closed, ready = self.count("open"), self.count("closed"), self.count("ready")
        docker("start", BROWSER)
        if not wait(lambda: self.count("ready") > ready, 10):
            raise Failed("the display did not start")
        code, text = self.ticket(self.visitor())
        step(f"{when}: nobody gets a ticket without the sign-in", code == 401, f"{code} {text[:300]}")

        viewer = self.see(when)
        viewer.send(struct.pack(">H", 1000), 8)
        viewer.tcp.close()
        gone = wait(lambda: self.count("closed") == closed + 1, 5)
        step(f"{when}: the relay ends when the page is closed", gone, log(BROWSER)[-300:])

        viewer = self.see(f"{when}, again")
        viewer.listen(SILENCE)
        alive = not viewer.closed and viewer.exchange(b"later")
        at = time.monotonic() - looked
        step(f"{when}: after {SILENCE} s without a key it still works", alive, f"{at:.0f} s after the worker's look")

        viewer.listen(45)
        step(f"{when}: the viewer closes when the worker stops the browser", viewer.closed)
        step(f"{when}: and the browser has stopped", wait(lambda: not self.running(BROWSER), 15))
        code, text = self.ticket()
        step(f"{when}: a stopped browser gives no ticket", code == 409, f"{code} {text[:300]}")
        step(f"{when}: two relays ran", self.count("open") == opened + 2, log(BROWSER)[-300:])

    def report(self, state: str, after: str | None = None) -> dict:
        def there():
            worker = self.page.workers().get("one")
            good = worker and worker["status"] == "online" and worker["link"]["state"] == state
            return worker if good and worker["last_heartbeat"] != after else None

        worker = wait(there, 200)
        step(f"the worker reports as {state}", worker, str(self.page.workers().get("one"))[:600])
        return worker

    def go(self) -> None:
        stack, page = self.stack, self.page
        self.containers()
        stack.up()
        page.sign_up(lambda: stack.logs("ui"))
        first = self.report("legacy")
        self.report("legacy", first["last_heartbeat"])  # Its own key counts from the second report on.
        self.path = f"/api/workers/{first['id']}/desktops/default/stream"
        self.look("beside the server")

        key = re.search(r'id="ui-key-full" value="([0-9a-f]{64})"', page.get("/fleet")[1])
        step("the Fleet page shows the server's id", key)
        stack.inside(1, "rm", "-f", "/data/desktops.json")
        stack.change(1, {"CASHPILOT_UI_KEY": key[1], "CASHPILOT_UI_FLEET_URL": stack.fleet_url})
        link = self.report("waiting")["link"]
        code, text = page.post(f"/api/workers/{first['id']}/pair", {"endpoint_id": link["presented_id"]})
        step("Pair is accepted", code == 200, f"{code} {text[:200]}")
        self.report("pinned")
        self.look("paired")


def main() -> int:
    parser = argparse.ArgumentParser(description="Look into a browser from the dashboard, with a real Docker.")
    parser.add_argument("programs", type=Path, help="folder with the Linux programs")
    parser.add_argument("--break", dest="broken", choices=("silent-relay",), help="the check must fail")
    args = parser.parse_args()
    # A cancelled run cleans up too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        run("docker", "compose", "version")
        with STACK(args.programs.resolve(), {1: "one"}) as stack:
            try:
                Viewer(stack, bool(args.broken)).go()
            except BaseException:
                for name in (*stack.containers.values(), PROXY, BROWSER):
                    lines = [line[:400] for line in log(name).splitlines()[-40:]]
                    print(f"::group::log of {name}", *lines, "::endgroup::", sep="\n", flush=True)
                raise
    except Failed as error:
        print(f"::error::FAILED: {error}", flush=True)
        return 1
    print(f"{time.monotonic() - STARTED:6.0f}s PASSED", flush=True)
    return 0


STACK = Stack
STARTED = time.monotonic()
if __name__ == "__main__":
    sys.exit(main())
