#!/usr/bin/env python3
"""Write the Docker socket proxy's policy for every shipped compose file.

The worker reaches Docker through a pinned sockguard container (see
docs/security-defaults.md). The shipped compose files read its policy from
cashpilot-socket-policy.yaml next to them, so the policy travels with the files
that pin the CashPilot release, and Compose 2.20 can read it (the inline
`content:` form needs 2.23.1). The app store files carry the policy inline,
because a store installs the compose file alone. This script is the one place
the policy is written: app/socket_policy.py builds it from its template plus
the exec commands the catalog declares (every ``node_read`` and
``address_read``, every ``docker.health_probe``, and the isolation check's
chain read for every ``node_firewall``), and this writes the policy file, the
same block into each inline file, and its fingerprint in every
CASHPILOT_PROXY_POLICY line.

    python scripts/socket_proxy_policy.py          # rewrite the files
    python scripts/socket_proxy_policy.py --check  # exit 1 if any is stale

A catalog change that adds a reader without running this fails
tests/test_socket_proxy.py: the proxy would refuse that reader.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from app import socket_policy  # noqa: E402
from app.socket_policy import (  # noqa: E402,F401
    ALLOWED_CALLS,
    BEGIN,
    DIGEST_RE,
    END,
    catalog_commands,
    compose_block,
    policy,
    render,
)

#: The policy file the shipped compose files read, at the top of the repository.
POLICY_FILE = socket_policy.POLICY_FILE
#: Compose files that read POLICY_FILE: only their fingerprints are written.
READS_POLICY_FILE = (
    "docker-compose.yml",
    "docker-compose.fleet.yml",
    "docker-compose.build.yml",
    "docker-compose.worker.yml",
)
COMPOSE_FILES = (
    *READS_POLICY_FILE,
    # The Runtipi package installs the same proxy, so it carries the same
    # policy, inline: Runtipi runs its own current Compose, so it needs no
    # side file (contrib/app-stores/README.md).
    "contrib/app-stores/runtipi/cashpilot/docker-compose.yml",
)
#: Files whose installer interpolates them twice. CasaOS resolves variables
#: when it imports a compose file, writes the result out, and Compose then
#: resolves that file again, so each `$` must be written `$$$$` to reach the
#: proxy as `$`. tests/test_app_store_templates.py checks the rest of the file.
TWICE_INTERPOLATED = ("contrib/app-stores/casaos/CashPilot/docker-compose.yml",)
#: The Unraid worker template carries no policy (the proxy reads a file that
#: the worker image writes, see unraid/cashpilot-socket-proxy.xml), only the
#: fingerprint a new install starts with.
UNRAID_WORKER = "unraid/cashpilot-worker.xml"
UNRAID_FINGERPRINT = re.compile(r'(Target="CASHPILOT_PROXY_POLICY" Default=")[0-9a-f]*(")')


def main(argv: list[str]) -> int:
    check = "--check" in argv
    blocks = {1: compose_block(), 2: compose_block(passes=2)}
    fingerprint = socket_policy.digest()
    stale = []
    path = ROOT / POLICY_FILE
    text = path.read_text() if path.exists() else None
    new = socket_policy.policy_file()
    if new != text:
        stale.append(POLICY_FILE)
        if not check:
            path.write_text(new)
    for name in (*COMPOSE_FILES, *TWICE_INTERPOLATED):
        path = ROOT / name
        text = path.read_text()
        reads = socket_policy.reads_policy_file(text) and BEGIN not in text
        if (name in READS_POLICY_FILE) != reads:
            raise SystemExit(
                f"{name} must {'read' if name in READS_POLICY_FILE else 'not read'} the policy from {POLICY_FILE}"
            )
        new = render(text, blocks[2 if name in TWICE_INTERPOLATED else 1], fingerprint)
        if new != text:
            stale.append(name)
            if not check:
                path.write_text(new)
    path = ROOT / UNRAID_WORKER
    text = path.read_text()
    if len(UNRAID_FINGERPRINT.findall(text)) != 1:
        raise SystemExit(f"{UNRAID_WORKER} must set CASHPILOT_PROXY_POLICY exactly once")
    new = UNRAID_FINGERPRINT.sub(rf"\g<1>{fingerprint}\g<2>", text)
    if new != text:
        stale.append(UNRAID_WORKER)
        if not check:
            path.write_text(new)
    if check and stale:
        print(f"Stale socket proxy policy in {', '.join(stale)}; run python scripts/socket_proxy_policy.py")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
