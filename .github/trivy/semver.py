"""Compare CashPilot image versions by SemVer precedence."""

import re
import sys

IDENTIFIERS = r"[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*"
VERSION = re.compile(rf"([0-9]+)\.([0-9]+)\.([0-9]+)(?:-({IDENTIFIERS}))?(?:\+{IDENTIFIERS})?")


def precedence(version: str) -> tuple:
    match = VERSION.fullmatch(version)
    if match is None:
        raise ValueError(f"Invalid version: {version!r}")
    major, minor, patch, prerelease = match.groups()
    identifiers = prerelease.split(".") if prerelease else []
    # Compare numeric identifiers as integers, ahead of ASCII text.
    ordered = tuple((False, int(part)) if part.isdigit() else (True, part) for part in identifiers)
    return int(major), int(minor), int(patch), prerelease is None, ordered


if __name__ == "__main__":
    try:
        print("true" if precedence(sys.argv[2]) > precedence(sys.argv[1]) else "false")
    except ValueError as error:
        sys.exit(str(error))
