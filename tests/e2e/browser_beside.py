#!/usr/bin/env python3
"""A worker that is not paired lets the server beside it open a browser, and nobody else.

    tests/e2e/browser_beside.py <folder with the Linux programs>

It starts the shipped docker-compose.yml with its real socket proxy and asks the worker for a view
from the server's container, over plain HTTP. Without a WebSocket key that opens nothing: 400 says
that the worker took the server for a neighbour, and 403 that the worker must be paired first.

fleet_stack.py says what it needs. Exit 0: every answer was right. It takes about a minute.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

from fleet_stack import Failed, Stack, docker, wait

# The network of an owner who gave the bridge a name: it could be one with a real network card.
NAMED, BRIDGE = "cashpilot-e2e-named", "cp-e2e-named"
ASK = r"""exec 3<>"/dev/tcp/$1/8081" || exit 7
printf 'GET /api/desktops/default/stream HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n' "$1" >&3
printf 'Authorization: Bearer %s\r\n\r\n' "$2" >&3
timeout 10 cat <&3"""


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    with Stack(Path(sys.argv[1]), {1: "local"}) as stack:
        stack.up()
        key = wait(lambda: stack.inside(1, "cat", "/data/.worker_key", check=False).strip(), 120)
        if not key:
            raise Failed(f"the worker did not join:\n{stack.logs(1)[-3000:]}")

        def view(address: str) -> int:
            answer = re.match(r"HTTP/1\.1 (\d+)", stack.inside("ui", "bash", "-c", ASK, "-", address, key, check=False))
            return int(answer[1]) if answer else 0

        label = ("--label", "cashpilot.deployed-by=worker")
        docker("network", "create", *label, "--opt", f"com.docker.network.bridge.name={BRIDGE}", NAMED)
        for who in ("ui", 1):
            docker("network", "connect", NAMED, stack.containers[who])
        networks = json.loads(docker("inspect", stack.containers[1], "--format", "{{json .NetworkSettings.Networks}}"))
        address = networks[NAMED]["IPAddress"]

        wrong = 0
        for what, where, wanted in (
            ("the network of docker-compose.yml", "cashpilot-worker", 400),
            ("a network with a bridge name of its own", address, 403),
        ):
            said = view(where)
            wrong += said != wanted
            print(f"{'PASS' if said == wanted else 'FAIL'}  {what}: {said}, wanted {wanted}", flush=True)
        if wrong:
            print(stack.logs(1)[-3000:])
        return int(wrong > 0)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Failed as error:
        print(f"FAIL  {error}")
        sys.exit(1)
