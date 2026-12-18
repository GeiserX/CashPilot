"""Pin the Unraid dashboard, worker and policy generator to one released version."""

import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

VERSION = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
REFERENCES = {
    "cashpilot.xml": ("<Repository>drumsergio/cashpilot:", "</Repository>"),
    "cashpilot-worker.xml": ("<Repository>drumsergio/cashpilot-worker:", "</Repository>"),
    "cashpilot-socket-proxy.xml": ("<Repository>drumsergio/cashpilot-socket-proxy:", "</Repository>"),
}


def pin(version: str) -> None:
    rendered = {}
    for name, (prefix, suffix) in REFERENCES.items():
        path = Path("unraid") / name
        original = path.read_text(encoding="utf-8")
        pattern = rf"{re.escape(prefix)}(?:{VERSION}|latest){re.escape(suffix)}"
        updated, count = re.subn(pattern, f"{prefix}{version}{suffix}", original)
        if count != 1:
            raise ValueError(f"{path}: expected one image reference, found {count}")
        ET.fromstring(updated)
        if updated != original:
            rendered[path] = updated

    # Validate the full set before writing any part of it.
    for path, updated in rendered.items():
        path.write_text(updated, encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) != 2 or not re.fullmatch(rf"v{VERSION}", sys.argv[1]):
        sys.exit("Usage: python3 .github/scripts/pin-unraid.py vX.Y.Z")
    try:
        pin(sys.argv[1][1:])
    except (OSError, ValueError, ET.ParseError) as exc:
        sys.exit(str(exc))
