"""Shared SSL context and bounded HTTP client defaults for cashpilot-ui.

Each ``httpx.AsyncClient()`` without an explicit ``verify`` context parses the
full CA bundle into a fresh OpenSSL ``X509_STORE``. Across 15+ cached
collectors plus periodic worker/API calls that adds ~10-12 MiB of
non-reclaimable anonymous memory. Sharing one lazily created ``ssl.SSLContext``
and bounding collector connection pools removes that overhead.
"""

from __future__ import annotations

import functools
import os
import ssl
from typing import Any

import httpx

#: Connection pool limits for cached earnings collectors: each collector polls
#: one provider sequentially once an hour, so 4 connections / 1 keepalive is
#: ample without holding 20 idle sockets per collector.
COLLECTOR_LIMITS = httpx.Limits(
    max_connections=4,
    max_keepalive_connections=1,
    keepalive_expiry=30.0,
)


#: The most read of one answer. All are far above the largest real one; they only
#: keep a broken answer from filling the memory. The largest a worker sends is a
#: backup bundle: 64 MiB of archive in base64, below 87 MiB.
MAX_WORKER_ANSWER = 128 * 1024 * 1024
MAX_PROVIDER_ANSWER = 32 * 1024 * 1024
MAX_EXPLORER_ANSWER = 8 * 1024 * 1024


class AnswerTooLarge(httpx.RequestError):
    """The answer passed the most this client reads into memory."""


def limit_answer(max_bytes: int = MAX_PROVIDER_ANSWER) -> dict[str, list[Any]]:
    """``event_hooks`` for an ``AsyncClient`` that reads whole answers: stop at ``max_bytes``, unpacked.

    Not for a client that streams: the hook reads the answer before the caller does.
    """

    async def read(response: httpx.Response) -> None:
        body = bytearray()
        async for chunk in response.aiter_bytes():
            body += chunk
            if len(body) > max_bytes:
                raise AnswerTooLarge(f"the answer is larger than {max_bytes} bytes", request=response.request)
        # What Response.aread() does with the bytes it read.
        response._content = bytes(body)

    return {"response": [read]}


@functools.lru_cache(maxsize=4)
def _cached_ssl_context(_cert_file: str | None, _cert_dir: str | None) -> ssl.SSLContext:
    return httpx.create_ssl_context()


def default_ssl_context() -> ssl.SSLContext:
    """Return a cached default SSLContext keyed on SSL_CERT_FILE and SSL_CERT_DIR."""
    return _cached_ssl_context(os.environ.get("SSL_CERT_FILE"), os.environ.get("SSL_CERT_DIR"))


def async_client(factory: Any = None, **kwargs: Any) -> httpx.AsyncClient:
    """Build an ``httpx.AsyncClient`` sharing ``default_ssl_context()`` unless ``verify`` is already bound."""
    ctor = httpx.AsyncClient if factory is None else factory
    partial_has_verify = isinstance(ctor, functools.partial) and "verify" in (ctor.keywords or {})
    partial_has_cert = isinstance(ctor, functools.partial) and "cert" in (ctor.keywords or {})
    if "verify" not in kwargs and "cert" not in kwargs and not partial_has_verify and not partial_has_cert:
        kwargs["verify"] = default_ssl_context()
    return ctor(**kwargs)
