"""Refresh the install command from the Compose asset the release just shipped.

The socket proxy policy file the compose file reads ships next to it in the
same asset folder; its checksum is pinned too. A release without one pins an
empty checksum, and the installer then fetches no policy file."""

import hashlib
import re
import sys
from pathlib import Path

#: The socket proxy policy file the compose file reads (app/socket_policy.py).
POLICY_FILE = "cashpilot-socket-policy.yaml"
_POLICY_FILE_RE = re.compile(r"^ *file: *(['\"]?)(\./)?" + re.escape(POLICY_FILE) + r"\1 *$", re.M)


def pin(tag: str, compose: Path, readme: Path) -> None:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError(f"Expected a stable release tag, got {tag!r}")
    compose_bytes = compose.read_bytes()
    digest = hashlib.sha256(compose_bytes).hexdigest()
    policy = compose.with_name(POLICY_FILE)
    if policy.exists():
        policy_digest = hashlib.sha256(policy.read_bytes()).hexdigest()
    elif _POLICY_FILE_RE.search(compose_bytes.decode("utf-8")):
        raise ValueError(f"{compose} reads {POLICY_FILE}, but {policy} is missing")
    else:
        policy_digest = ""
    original = readme.read_text(encoding="utf-8")
    updated, count = re.subn(
        r"(?m)^release=v[0-9]+\.[0-9]+\.[0-9]+\nchecksum=[0-9a-f]{64}\npolicy_checksum=(?:[0-9a-f]{64})?$",
        f"release={tag}\nchecksum={digest}\npolicy_checksum={policy_digest}",
        original,
    )
    if count != 1:
        raise ValueError(f"{readme}: expected one release, checksum and policy_checksum group, found {count}")
    if updated != original:
        readme.write_text(updated, encoding="utf-8")


if __name__ == "__main__":
    try:
        tag, compose, readme = sys.argv[1:]
        pin(tag, Path(compose), Path(readme))
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
