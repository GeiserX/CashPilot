"""PacketStream earnings collector.

Authenticates via JWT cookie and scrapes dashboard data from
the PacketStream web interface.
"""

from __future__ import annotations

import json
import logging
import math
import re
from html.parser import HTMLParser

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

API_BASE = "https://app.packetstream.io"


_SCRIPT_TYPES = {"", "module", "application/javascript", "text/javascript", "application/ecmascript", "text/ecmascript"}
_JS_SPACE_OR_COMMENT = re.compile(r"\s+|//[^\r\n\u2028\u2029]*|/\*(?:[^*]|\*(?!/))*\*/")
_USER_DATA = re.compile(r"window\.userData\s*=\s*(?=\{)")


class _AccountScripts(HTMLParser):
    """Collect executable inline scripts. HTML comments and data blocks do not qualify."""

    # Older supported Python versions only treat script and style as raw text.
    CDATA_CONTENT_ELEMENTS = (
        *HTMLParser.CDATA_CONTENT_ELEMENTS,
        "iframe",
        "noembed",
        "noframes",
        "noscript",
        "plaintext",
        "textarea",
        "title",
        "xmp",
    )

    def __init__(self) -> None:
        super().__init__()
        self.scripts: list[str] = []
        self._current: list[str] | None = None
        self._inert: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag in {"template", "plaintext"}:
            self._inert.append(tag)
        if tag != "script" or self._inert or any(key == "src" for key, _ in attrs):
            return
        script_type = next((value or "" for key, value in attrs if key == "type"), "").strip().lower()
        if script_type != "module" and any(key == "nomodule" for key, _ in attrs):
            return
        if script_type in _SCRIPT_TYPES:
            self._current = []

    def handle_data(self, data: str) -> None:
        if self._current is not None:
            self._current.append(data)

    def handle_endtag(self, tag: str) -> None:
        if tag == "template" and self._inert and self._inert[-1] == tag:
            self._inert.pop()
        if tag == "script" and self._current is not None:
            self.scripts.append("".join(self._current))
            self._current = None


def _skip_space_and_comments(script: str, start: int = 0) -> int:
    while prefix := _JS_SPACE_OR_COMMENT.match(script, start):
        start = prefix.end()
    return start


def _legacy_balance(html: str) -> float | None:
    if html.lstrip().startswith("window.userData"):
        scripts = [html]
    else:
        parser = _AccountScripts()
        parser.feed(html)
        parser.close()
        scripts = parser.scripts

    for script in scripts:
        # The legacy layout starts its account-data script with the assignment.
        match = _USER_DATA.match(script, _skip_space_and_comments(script))
        if not match:
            continue
        try:
            user_data, end = json.JSONDecoder().raw_decode(script, match.end())
            end = _skip_space_and_comments(script, end)
            # The object has to be the whole assigned value. A following
            # operator could change the result of the JavaScript expression.
            if end < len(script) and script[end] != ";":
                continue
            raw = user_data.get("balance")
            if isinstance(raw, str) and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", raw):
                raw = float(raw)
            if isinstance(raw, (int, float)) and not isinstance(raw, bool):
                balance = float(raw)
                if math.isfinite(balance) and balance >= 0:
                    return balance
        except (ValueError, OverflowError):
            continue
    return None


class PacketStreamCollector(BaseCollector):
    """Collect earnings from PacketStream's dashboard."""

    platform = "packetstream"

    def __init__(self, auth_token: str) -> None:
        super().__init__()
        self.auth_token = auth_token

    async def collect(self) -> EarningsResult:
        """Fetch current PacketStream balance by scraping dashboard."""
        try:
            cookies = {"auth": self.auth_token}
            client = self._get_client(cookies=cookies)

            async def _fetch() -> httpx.Response:
                return await client.get(f"{API_BASE}/dashboard")

            resp = await self._retry(_fetch)

            # An expired session answers 302 -> /login. The client does not follow
            # redirects, so the 302 itself is the signal, not the final URL.
            to_login = resp.is_redirect and "/login" in resp.headers.get("location", "")
            if resp.status_code in (401, 403) or to_login or "/login" in str(resp.url):
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="Authentication failed — check auth JWT cookie",
                    error_kind=base.KIND_AUTH,
                )

            resp.raise_for_status()
            html = resp.text

            balance = 0.0
            parsed = False

            # Pattern 1: the Balance metric card (current layout).
            #   <div class="card metric-card metric-card-balance">
            #     <h2 class=metric-title>Balance</h2>
            #     <p class="card-subtitle ...">Available Funds
            #     <h2 class="default-font fw-600">$2.12</h2>
            # Anchored on the semantic class, NOT a heading level: the heading has
            # already moved once (<h3>Balance</h3> -> <h2 class=metric-title>), which
            # is what silently broke this collector. The markup is also minified with
            # unquoted attributes, so do not require quotes around class values.
            match = re.search(
                r"metric-card-balance.{0,400}?\$\s*([\d,]+(?:\.\d+)?)",
                html,
                re.DOTALL,
            )
            if match:
                balance = float(match.group(1).replace(",", ""))
                parsed = True

            # Pattern 2: the older Balance card layout.
            if not parsed:
                match = re.search(
                    r"<h3>Balance</h3>.*?<h2[^>]*>\$?([\d.]+)</h2>",
                    html,
                    re.DOTALL,
                )
                if match:
                    balance = float(match.group(1))
                    parsed = True

            # Pattern 3: window.userData JSON (legacy).
            if not parsed:
                legacy_balance = _legacy_balance(html)
                if legacy_balance is not None:
                    balance = legacy_balance
                    parsed = True

            if not parsed:
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="Could not parse balance from dashboard — page structure may have changed",
                    error_kind=base.KIND_SHAPE,
                )

            return EarningsResult(
                platform=self.platform,
                balance=round(balance, 4),
                currency="USD",
            )
        except Exception as exc:
            base.log_failure(logger, "PacketStream", exc)
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=base.describe_exception(exc),
                error_kind=base.classify_exception(exc),
            )
