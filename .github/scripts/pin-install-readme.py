"""Refresh the install command from the Compose asset the release just shipped."""

import hashlib
import re
import sys
from pathlib import Path


def pin(tag: str, compose: Path, readme: Path) -> None:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError(f"Expected a stable release tag, got {tag!r}")
    digest = hashlib.sha256(compose.read_bytes()).hexdigest()
    original = readme.read_text(encoding="utf-8")
    updated, count = re.subn(
        r"(?m)^release=v[0-9]+\.[0-9]+\.[0-9]+\nchecksum=[0-9a-f]{64}$",
        f"release={tag}\nchecksum={digest}",
        original,
    )
    if count != 1:
        raise ValueError(f"{readme}: expected one release and checksum pair, found {count}")
    if updated != original:
        readme.write_text(updated, encoding="utf-8")


if __name__ == "__main__":
    try:
        tag, compose, readme = sys.argv[1:]
        pin(tag, Path(compose), Path(readme))
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
