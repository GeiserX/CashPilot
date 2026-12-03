"""PacketStream earnings collector.

Authenticates via JWT cookie and scrapes dashboard data from
the PacketStream web interface.
"""

from __future__ import annotations

import json
import logging
import math
import re

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

API_BASE = "https://app.packetstream.io"


# Ignore text and comments before looking for the legacy account assignment.
_USER_DATA = re.compile(
    r'"(?:\\.|[^"\\])*"'
    r"|'(?:\\.|[^'\\])*'"
    r"|\x60(?:\\.|[^\x60\\])*\x60"
    r"|//[^\r\n]*|/\*.*?\*/"
    r"|(?P<assignment>(?<![\w.#$\u200c\u200d])window\.userData\s*=\s*(?=\{))",
    re.DOTALL,
)


def _legacy_balance(html: str) -> float | None:
    scripts = re.findall(
        r"<script(?=[\t\n\f\r />])[^>]*>(.*?)</script(?=[\t\n\f\r />])[^>]*>",
        html,
        re.DOTALL | re.IGNORECASE,
    )
    if not scripts and html.lstrip().startswith("window.userData"):
        scripts = [html]
    for script in scripts:
        for match in _USER_DATA.finditer(script):
            if match.lastgroup != "assignment":
                continue
            try:
                user_data, _ = json.JSONDecoder().raw_decode(script, match.end())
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
