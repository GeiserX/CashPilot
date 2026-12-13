#!/usr/bin/env python3
"""Issue a CashPilotClub supporter key (app/supporter_key.py has the format).

The private signing key never sits in this repository. It is read from the
environment variable CPC_SUPPORTER_SIGNING_KEY (the PEM text) or from the file
given with --key-file. The owner keeps it in the vault, in the item
"CashPilotClub supporter key signing key (Ed25519)".

Usage:
    CPC_SUPPORTER_SIGNING_KEY="$(vault-cred <item id>)" \\
        python scripts/issue_supporter_key.py --name "Ada" > key.txt
    python scripts/issue_supporter_key.py --key-file /path/to/key.pem

Prints the key on stdout and nothing else, so it can go straight into a file
or a message. Standalone: it imports nothing from app/, and
tests/test_supporter_key.py checks that the app accepts what it prints.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import sys
import unicodedata
from datetime import UTC, date, datetime
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import load_pem_private_key

PREFIX = "CPC1"
ENV = "CPC_SUPPORTER_SIGNING_KEY"
MAX_NAME_CHARS = 64
GROUP = 8


def sign(private_key: Ed25519PrivateKey, kid: str, issued: date, name: str | None = None) -> str:
    """The key text: CPC1 then dash-grouped base32 of payload + signature."""
    payload: dict[str, object] = {"v": 1, "kid": kid, "iat": issued.isoformat()}
    if name:
        payload["name"] = name
    raw = json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    body = base64.b32encode(raw + private_key.sign(raw)).decode("ascii").rstrip("=")
    groups = [body[i : i + GROUP] for i in range(0, len(body), GROUP)]
    return "-".join([PREFIX, *groups])


def load_private_key(pem: bytes) -> Ed25519PrivateKey:
    key = load_pem_private_key(pem, password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise SystemExit("the signing key is not an Ed25519 private key")
    return key


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--key-file", type=Path, help=f"PEM file with the private key (default: ${ENV})")
    parser.add_argument("--kid", default="k1", help="key id of the signing key (default: k1)")
    parser.add_argument("--name", help=f"display name the supporter chose, at most {MAX_NAME_CHARS} characters")
    parser.add_argument("--date", type=date.fromisoformat, help="issue date, YYYY-MM-DD (default: today, UTC)")
    args = parser.parse_args(argv)

    if args.key_file:
        pem = args.key_file.read_bytes()
    elif os.environ.get(ENV):
        pem = os.environ[ENV].encode("utf-8")
    else:
        parser.error(f"give --key-file or set {ENV}")
    raw_name = args.name or ""
    if any(unicodedata.category(ch) in ("Cc", "Cf") and not ch.isspace() for ch in raw_name):
        parser.error("--name has control or formatting characters")
    name = " ".join(raw_name.split()) or None
    if name and len(name) > MAX_NAME_CHARS:
        parser.error(f"--name is longer than {MAX_NAME_CHARS} characters")
    issued = args.date or datetime.now(UTC).date()
    print(sign(load_private_key(pem), args.kid, issued, name))
    return 0


if __name__ == "__main__":
    sys.exit(main())
