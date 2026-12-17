"""Read a bearer token from an Authorization header.

RFC 7235 makes the auth scheme case-insensitive, so "bearer KEY" and
"BEARER KEY" are the same request as "Bearer KEY". Every inbound check used to
compare the whole header against f"Bearer {key}", which refused them with a 401
that gave no reason. The token itself stays exact.
"""

from __future__ import annotations

import hmac


def _raw_token(header: str | None) -> str | None:
    """The substring after a case-insensitive ``Bearer `` scheme, or None."""
    if not isinstance(header, str):
        return None
    scheme, sep, value = header.lstrip().partition(" ")
    if not sep or scheme.lower() != "bearer":
        return None
    return value


def token(header: str | None) -> str:
    """The token of a Bearer header, or "" for no header, another scheme, or no token."""
    raw = _raw_token(header)
    return raw.strip() if raw is not None else ""


def matches(header: str | None, expected: str) -> bool:
    """Whether the header carries ``expected`` as its bearer token, compared in constant time.

    An empty ``expected`` (the key is not set) matches nothing. When ``expected``
    itself carries leading or trailing whitespace (as preserved by ``fleet_key``
    and ``METRICS_TOKEN``), compare against the raw post-scheme value so the
    exact configured key still matches.
    """
    if not expected:
        return False
    raw = _raw_token(header)
    if raw is None:
        return False
    candidate = raw if expected != expected.strip() else raw.strip()
    return hmac.compare_digest(candidate.encode(), expected.encode())
