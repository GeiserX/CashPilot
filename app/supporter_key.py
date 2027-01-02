"""The optional supporter key (Settings > About).

Someone who funds CashPilotClub gets a key. Pasted in Settings > About, a
valid key shows a small thank-you mark there. That is all it does. Nothing in
CashPilot is locked behind it: no feature, limit or reminder differs with or
without a key. The key is checked here, offline, against the public keys
below, and no request leaves the box to check it.

A key is ``CPC1`` followed by base32 (RFC 4648, no padding) of two parts: the
payload, a compact UTF-8 JSON object, then its 64-byte Ed25519 signature. The
key is base32 and not base64url because base64url uses ``-`` as a letter:
base32 lets a pasted key keep or lose its dashes, spaces, line breaks and
letter case and still read the same.

The payload holds ``v`` (1), ``kid`` (which signing key), ``iat`` (the issue
date, YYYY-MM-DD) and an optional ``name`` the supporter chose. Never an
email.

``cashpilot-tools-release issue-supporter-key`` (``rust/tools-release``) issues
keys. It reads the private key from outside this repository; only the public
half lives here.
"""

from __future__ import annotations

import base64
import binascii
import json
import re
import unicodedata
from dataclasses import dataclass
from datetime import date

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

#: The config key the entered key is kept under.
CONFIG_KEY = "supporter_key"

PREFIX = "CPC1"
SIGNATURE_BYTES = 64
#: A longer paste is not a key; it is refused before any decoding.
MAX_KEY_CHARS = 1024
MAX_NAME_CHARS = 64

#: Key id -> raw 32-byte Ed25519 public key, base64. The private half of
#: ``k1`` is only in the owner's vault. A new signing key gets a new id here,
#: and the old id stays so the keys it signed keep working.
PUBLIC_KEYS: dict[str, str] = {
    "k1": "peFRx/srja2HUlZUy1krqjzKKIADhxd7s8l/9Zt9Xyo=",
}

_SEPARATORS = re.compile(r"[\s\-]+")
_DATE = re.compile(r"\d{4}-\d{2}-\d{2}")


@dataclass(frozen=True)
class Supporter:
    kid: str
    issued: str
    name: str | None


def normalize(text: str) -> str:
    """The key without the spaces, line breaks and dashes a paste can add, in upper case."""
    return _SEPARATORS.sub("", text).upper()


def verify(text: object, keys: dict[str, str] | None = None) -> Supporter | None:
    """The supporter a key names, or None when it is not a valid key.

    Never raises on bad input: whatever was pasted is either a key signed by
    one of ``keys`` (default :data:`PUBLIC_KEYS`) or None.
    """
    if not isinstance(text, str) or len(text) > MAX_KEY_CHARS:
        return None
    flat = normalize(text)
    if not flat.startswith(PREFIX):
        return None
    body = flat[len(PREFIX) :]
    try:
        blob = base64.b32decode(body + "=" * (-len(body) % 8))
    except (binascii.Error, ValueError):
        return None
    if len(blob) <= SIGNATURE_BYTES:
        return None
    payload, signature = blob[:-SIGNATURE_BYTES], blob[-SIGNATURE_BYTES:]
    try:
        data = json.loads(payload.decode("utf-8"), object_pairs_hook=_no_duplicate_keys)
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(data, dict) or type(data.get("v")) is not int or data["v"] != 1:
        return None
    kid = data.get("kid")
    public = (PUBLIC_KEYS if keys is None else keys).get(kid) if isinstance(kid, str) else None
    if not public:
        return None
    try:
        Ed25519PublicKey.from_public_bytes(base64.b64decode(public)).verify(signature, payload)
    except (InvalidSignature, ValueError, binascii.Error):
        return None
    issued = data.get("iat")
    if not isinstance(issued, str) or not _DATE.fullmatch(issued):
        return None
    try:
        date.fromisoformat(issued)
    except ValueError:
        return None
    name = data.get("name")
    if name is not None:
        if not isinstance(name, str):
            return None
        name = tidy_name(name)[:MAX_NAME_CHARS] or None
    return Supporter(kid=kid, issued=issued, name=name)


def _no_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    """json.loads hook: a payload that names a field twice is not a key we issued."""
    data = dict(pairs)
    if len(data) != len(pairs):
        raise ValueError("duplicate key")
    return data


def tidy_name(name: str) -> str:
    """Drop control and format characters (bidi overrides, NUL, ESC), then collapse whitespace."""
    kept = "".join(ch for ch in name if unicodedata.category(ch) not in ("Cc", "Cf") or ch.isspace())
    return " ".join(kept.split())


def view(stored: str | None) -> dict[str, object]:
    """What Settings > About shows for the stored key. The key itself never leaves the server."""
    supporter = verify(stored) if stored else None
    return {
        "supporter": supporter is not None,
        "name": supporter.name if supporter else None,
        "issued": supporter.issued if supporter else None,
        # Something is stored, valid or not: Settings offers to remove it.
        "stored": bool(stored),
    }
