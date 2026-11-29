"""Validate CashPilot version tags and compare versions by SemVer precedence."""

import re
import sys

IDENTIFIERS = r"[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*"
NUMBER = r"0|[1-9][0-9]*"
VERSION = re.compile(rf"({NUMBER})\.({NUMBER})\.({NUMBER})(?:-({IDENTIFIERS}))?(?:\+{IDENTIFIERS})?")


def precedence(version: str) -> tuple:
    match = VERSION.fullmatch(version)
    if match is None:
        raise ValueError(f"Invalid version: {version!r}")
    major, minor, patch, prerelease = match.groups()
    identifiers = prerelease.split(".") if prerelease else []
    if any(part.isdigit() and len(part) > 1 and part.startswith("0") for part in identifiers):
        raise ValueError(f"Invalid version: {version!r}")
    # Compare numeric identifiers as integers, ahead of ASCII text.
    ordered = tuple((False, int(part)) if part.isdigit() else (True, part) for part in identifiers)
    return int(major), int(minor), int(patch), prerelease is None, ordered


if __name__ == "__main__":
    try:
        if sys.argv[1] == "--check-tag":
            version = sys.argv[2]
            if "+" in version or len(version) > 128:
                raise ValueError(f"Version cannot be used as a Docker tag: {version!r}")
            precedence(version)
        else:
            print("true" if precedence(sys.argv[2]) > precedence(sys.argv[1]) else "false")
    except ValueError as error:
        sys.exit(str(error))
