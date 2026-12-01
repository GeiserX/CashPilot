"""Shared SSL context and bounded HTTP client defaults for cashpilot-ui.

Each ``httpx.AsyncClient()`` without an explicit ``verify`` context parses the
full CA bundle into a fresh OpenSSL ``X509_STORE``. Across 15+ cached
collectors plus periodic worker/API calls that adds ~10-12 MiB of
non-reclaimable anonymous memory. Sharing one lazily created ``ssl.SSLContext``
and bounding collector connection pools removes that overhead.
"""

from __future__ import annotations

import ssl
from functools import lru_cache

import httpx

#: Connection pool limits for cached earnings collectors: each collector polls
#: one provider sequentially once an hour, so 4 connections / 1 keepalive is
#: ample without holding 20 idle sockets per collector.
COLLECTOR_LIMITS = httpx.Limits(
    max_connections=4,
    max_keepalive_connections=1,
    keepalive_expiry=30.0,
)


@lru_cache(maxsize=1)
def default_ssl_context() -> ssl.SSLContext:
    """Return one process-wide default SSLContext (respects SSL_CERT_FILE/DIR)."""
    return httpx.create_ssl_context()
