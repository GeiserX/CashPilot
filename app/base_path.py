"""Serve the dashboard under a path prefix that a trusted reverse proxy names.

Home Assistant's ingress shows an add-on's web UI inside Home Assistant, at
``/api/hassio_ingress/<token>/`` on Home Assistant's own address. The proxy
strips that prefix before the request reaches the app and names it in the
``X-Ingress-Path`` header (Home Assistant also sends it as
``X-Forwarded-Prefix``, the name other proxies use). The pages must then put the
prefix in front of every link, script, form and API call, or the browser asks
Home Assistant for ``/static/...`` and gets nothing.

Only a proxy listed in ``CASHPILOT_BASE_PATH_PROXIES`` (IP addresses or CIDR
ranges, comma-separated; Home Assistant's is 172.30.32.2) is believed. Any
other client could send the header too, and a forged prefix would point the
page's scripts somewhere else. Empty by default, so nothing changes for an
install that does not set it.

The middleware follows the ASGI spec: ``root_path`` is the prefix and ``path``
is the full path the browser asked for, so Starlette routes on the rest and
builds URLs (redirects, ``request.url``) with the prefix in them.
"""

from __future__ import annotations

import functools
import ipaddress
import logging
import os
import re
from typing import Any

from starlette.routing import Mount

logger = logging.getLogger(__name__)

ENV = "CASHPILOT_BASE_PATH_PROXIES"
#: The headers a proxy names the prefix in, in order of preference.
HEADERS = (b"x-ingress-path", b"x-forwarded-prefix")
#: An absolute path of plain URL characters: no "..", no "//", no quotes or
#: angle brackets, nothing a template or a script would have to escape.
_PREFIX = re.compile(r"/[A-Za-z0-9._~-]+(?:/[A-Za-z0-9._~-]+)*")
_MAX = 200
#: Set on the scope when the prefix came from a trusted proxy: the response
#: may then be framed by a page of the same origin (the proxy's own page).
SCOPE_KEY = "cashpilot.base_path"


def _networks(raw: str) -> tuple[ipaddress.IPv4Network | ipaddress.IPv6Network, ...]:
    nets = []
    for item in raw.split(","):
        item = item.strip()
        if not item:
            continue
        try:
            nets.append(ipaddress.ip_network(item, strict=False))
        except ValueError:
            logger.warning("%s: %r is not an IP address or range; ignored", ENV, item)
    return tuple(nets)


_TRUSTED = _networks(os.getenv("CASHPILOT_BASE_PATH_PROXIES", ""))


def clean_prefix(value: str) -> str | None:
    """The prefix without a trailing slash, or None if it is not a plain absolute path."""
    value = value.strip().rstrip("/")
    if not value or len(value) > _MAX or not _PREFIX.fullmatch(value):
        return None
    if any(part in (".", "..") for part in value.split("/")):
        return None
    return value


def trusted(host: str | None, networks=None) -> bool:
    """Whether ``host``, the direct peer of this connection, is a listed proxy."""
    nets = _TRUSTED if networks is None else networks
    if not host or not nets:
        return False
    try:
        addr = ipaddress.ip_address(host)
    except ValueError:
        return False
    return any(addr in net for net in nets)


class BasePathMiddleware:
    """Put a trusted proxy's prefix into the ASGI scope (pure ASGI, so streaming is untouched)."""

    def __init__(self, app, networks=None):
        self.app = app
        self._networks = networks

    @property
    def networks(self):
        return _TRUSTED if self._networks is None else self._networks

    async def __call__(self, scope, receive, send):
        if scope["type"] in ("http", "websocket") and self.networks:
            prefix = self._prefix(scope)
            if prefix:
                scope = dict(scope)
                scope["root_path"] = prefix
                path = scope.get("path", "")
                if not (path == prefix or path.startswith(prefix + "/")):
                    scope["path"] = prefix + path
                    raw = scope.get("raw_path")
                    if raw is not None:
                        scope["raw_path"] = prefix.encode() + raw
                scope[SCOPE_KEY] = prefix
        await self.app(scope, receive, send)

    def _prefix(self, scope) -> str | None:
        client = scope.get("client")
        if not trusted(client[0] if client else None, self.networks):
            return None
        headers = dict(scope.get("headers") or [])
        for name in HEADERS:
            value = headers.get(name)
            if value is not None:
                prefix = clean_prefix(value.decode("latin-1"))
                if prefix and clashes(prefix, scope.get("app")):
                    _warn_clash(prefix)
                    return None
                return prefix
        return None


def clashes(prefix: str, app: Any) -> bool:
    """Whether ``prefix`` is also the start of a path the app serves.

    The pages and this middleware take a path that starts with the prefix as
    one that already carries it. Under a prefix like /api, /fleet or
    /api/services/honeygain (a value of /api/services/{slug}) that is also
    true of the app's own paths, so their links and calls would break. A
    mount (/static, /i18n) serves everything below its path. Home
    Assistant's /api/hassio_ingress/<token> starts no path of the app.
    """
    return _clashes(prefix, app)


@functools.lru_cache(maxsize=64)
def _clashes(prefix: str, app: Any) -> bool:
    # Cached: a proxy sends the same prefix on every request, and the walk
    # covers every route. Only a listed proxy's prefix gets here.
    parts = prefix.strip("/").split("/")
    return any(_starts(parts, path, mount) for path, mount in _paths(getattr(app, "routes", None)))


_PARAM = re.compile(r"\{[^{}]*\}")


@functools.lru_cache(maxsize=1024)
def _segment(pattern: str) -> re.Pattern[str]:
    """One path segment of a route as a regex: each {param} stands for any text."""
    pieces = _PARAM.split(pattern)
    return re.compile("[^/]+".join(re.escape(piece) for piece in pieces))


def _starts(parts: list[str], path: str, mount: bool) -> bool:
    """Whether some path ``path`` serves starts with the segments ``parts``."""
    pattern = path.strip("/").split("/") if path.strip("/") else []
    for i, part in enumerate(parts):
        if i >= len(pattern):
            return mount
        segment = pattern[i]
        if segment.endswith(":path}") and segment.startswith("{"):
            return True
        if not _segment(segment).fullmatch(part):
            return False
    return True


def _paths(routes, base: str = ""):
    """Every path pattern under ``routes``, through included routers, each
    with whether it is a mount.

    Recent FastAPI keeps each include_router call as one pathless entry that
    holds the router and its prefix (``original_router``, ``include_context``)
    instead of copying its routes into ``app.routes``; older versions copy
    them. Both shapes are walked. tests/test_base_path.py checks that /fleet,
    which an included router serves, is found.
    """
    for route in routes or ():
        path = getattr(route, "path", "") or ""
        if path:
            yield base + path, isinstance(route, Mount)
        inner = getattr(route, "original_router", None)
        if inner is not None:
            context = getattr(route, "include_context", None)
            yield from _paths(getattr(inner, "routes", None), base + (getattr(context, "prefix", "") or ""))


_warned: set[str] = set()


def _warn_clash(prefix: str) -> None:
    if prefix not in _warned:
        _warned.add(prefix)
        logger.warning("%s: the prefix %r is also the start of the dashboard's own paths; ignored", ENV, prefix)


def of(request: Any) -> str:
    """The prefix this request came in under, or "" (the dashboard's own address)."""
    scope = getattr(request, "scope", None)
    value = scope.get(SCOPE_KEY, "") if isinstance(scope, dict) else ""
    return value if isinstance(value, str) else ""


def url(request: Any, path: str) -> str:
    """``path`` (absolute, from the app's root) as the browser must ask for it."""
    return of(request) + path


def cookie_path(request: Any) -> str:
    """The path a cookie set on this request should carry."""
    return of(request) or "/"


def route_path(request: Any) -> str:
    """The path the app routes on, without the prefix a trusted proxy put in front.

    ``request.url.path`` is the path the browser asked for, so under a prefix it
    starts with the prefix. A check like "is this /api/proxies?" must use this
    instead, or it never matches under Home Assistant's ingress.
    """
    scope = getattr(request, "scope", None)
    if not isinstance(scope, dict):
        return ""
    path = scope.get("path", "") or ""
    root = scope.get("root_path", "") or ""
    if root and (path == root or path.startswith(root + "/")):
        return path[len(root) :] or "/"
    return path
