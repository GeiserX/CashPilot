"""Bytelixir earnings collector.

Bytelixir is a Laravel app with hCaptcha on login, so automated login
is not possible. Users must extract session cookies from their browser.

To get the cookie: open dash.bytelixir.com, log in (tick "Remember Me"),
press F12 > Application > Cookies, and copy the `bytelixir_session` value.

Earnings are obtained by scraping the server-rendered dashboard HTML.
Balances are rendered as split ``<span>`` tags (a ``$`` span, the
integer+decimal text, then a trailing precision span), which a regex
extracts and reassembles.  The ``/api/v1/user`` endpoint only returns the
*withdrawable* balance (always 0 until the payout threshold is reached),
**not** the total earned amount shown on the dashboard.

Note: session lifetime depends on "Remember Me" — with it ticked, cookies
last days/weeks. Without it, they expire quickly. When expired, the collector
returns an error that surfaces as a notification in the CashPilot UI.
"""

from __future__ import annotations

import logging
import re
from typing import Any
from urllib.parse import unquote

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

API_BASE = "https://dash.bytelixir.com"


class BytelixirCollector(BaseCollector):
    """Collect earnings from Bytelixir using a session cookie."""

    platform = "bytelixir"

    # The Laravel "remember me" cookie name — constant per app guard.
    _REMEMBER_COOKIE = "remember_web_59ba36addc2b2f9401580f014c7f58ea4e30989d"

    def __init__(
        self,
        session_cookie: str,
        remember_web: str = "",
        xsrf_token: str = "",
    ) -> None:
        super().__init__()
        self.session_cookie = unquote(session_cookie)
        self.remember_web = unquote(remember_web) if remember_web else ""
        self.xsrf_token = unquote(xsrf_token) if xsrf_token else ""

    # ------------------------------------------------------------------
    # Internal helpers
    # ------------------------------------------------------------------

    def _get_client(self, **kwargs: Any) -> httpx.AsyncClient:
        """Return a reusable httpx client with all session cookies pre-set."""
        if self._client is None or self._client.is_closed:
            cookies = httpx.Cookies()
            cookies.set(
                "bytelixir_session",
                self.session_cookie,
                domain="dash.bytelixir.com",
            )
            if self.remember_web:
                cookies.set(
                    self._REMEMBER_COOKIE,
                    self.remember_web,
                    domain="dash.bytelixir.com",
                )
            if self.xsrf_token:
                cookies.set(
                    "XSRF-TOKEN",
                    self.xsrf_token,
                    domain="dash.bytelixir.com",
                )
            from app import http_client

            self._client = httpx.AsyncClient(
                timeout=30,
                cookies=cookies,
                follow_redirects=True,
                verify=http_client.default_ssl_context(),
                limits=http_client.COLLECTOR_LIMITS,
            )
        return self._client

    @staticmethod
    def _browser_headers(*, accept: str = "text/html") -> dict[str, str]:
        return {
            "User-Agent": (
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36"
            ),
            "Accept": accept,
        }

    def _fallback_unusable(self, why: str) -> EarningsResult:
        """The API fallback answered, but its figure is not the balance."""
        return EarningsResult(
            platform=self.platform,
            balance=0.0,
            error=(
                f"Could not read the total from the ByteLixir dashboard page. {why}. "
                "That is not your total, so CashPilotClub stored nothing and tries again on the next collection."
            ),
            # The session worked (the API answered); only the figure is missing.
            error_kind=base.KIND_UNREAD,
        )

    @staticmethod
    def _parse_balance_from_html(html: str) -> float | None:
        """Extract the USD balance from server-rendered HTML.

        Bytelixir renders balances as split-span dollar amounts::

            <span>$</span>0.04<span class="text-2xs">025</span>

        The integer+decimal part sits between two spans; the trailing
        precision digits are inside the next ``<span>``.  There are
        typically several instances (mobile + desktop + withdrawable).
        We return the first non-zero value found.
        """
        # Pattern: <span>$</span>DIGITS<span...>DIGITS</span>
        matches = re.findall(
            r"<span>\$</span>(\d+\.\d+)<span[^>]*>(\d*)</span>",
            html,
        )
        for main, extra in matches:
            try:
                val = float(main + extra)
                if val > 0:
                    return val
            except (ValueError, TypeError):
                continue

        # If all matched values are 0, return the first one
        if matches:
            try:
                return float(matches[0][0] + matches[0][1])
            except (ValueError, TypeError):
                pass

        return None

    # ------------------------------------------------------------------
    # Public API
    # ------------------------------------------------------------------

    async def collect(self) -> EarningsResult:
        """Fetch current Bytelixir earnings.

        Primary method: scrape the dashboard HTML, reassembling the balance
        from split ``<span>`` tags via regex.
        Fallback: ``/api/v1/user`` JSON endpoint.
        """
        try:
            client = self._get_client()

            # --- 1. Try scraping the dashboard HTML ---------------
            # Use the root URL — when authenticated it redirects to
            # the localised dashboard (e.g. /en).  When not
            # authenticated it redirects to /login.
            async def _fetch_html() -> httpx.Response:
                return await client.get(
                    f"{API_BASE}/",
                    headers=self._browser_headers(),
                )

            html_resp = await self._retry(_fetch_html)

            # A redirect to /login means session expired.
            final_path = html_resp.url.path
            if final_path.startswith("/login"):
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="Session expired — refresh bytelixir_session cookie in Settings",
                    error_kind=base.KIND_AUTH,
                )

            if html_resp.status_code == 200:
                scraped = self._parse_balance_from_html(html_resp.text)
                if scraped is not None:
                    logger.info(
                        "Bytelixir balance from HTML scrape: %s",
                        scraped,
                    )
                    return EarningsResult(
                        platform=self.platform,
                        balance=round(scraped, 4),
                        currency="USD",
                    )

            # --- 2. Fallback: JSON API ----------------------------
            async def _fetch_api() -> httpx.Response:
                return await client.get(
                    f"{API_BASE}/api/v1/user",
                    headers=self._browser_headers(accept="application/json")
                    | {
                        "X-Requested-With": "XMLHttpRequest",
                        "Referer": f"{API_BASE}/en",
                        "Origin": API_BASE,
                    },
                )

            api_resp = await self._retry(_fetch_api)

            if api_resp.status_code == 401:
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="Session expired — refresh bytelixir_session cookie in Settings",
                    error_kind=base.KIND_AUTH,
                )

            api_resp.raise_for_status()
            data = api_resp.json()

            # Response shape: {"data": {"balance": "0.0000000000", ...}}
            # NOTE: /api/v1/user returns *withdrawable* balance only, not
            # total earned.  Flag this so the user knows it's approximate.
            user_data = data.get("data", {})
            balance_str = user_data.get("balance", "0")
            balance = round(float(balance_str), 4)

            # The withdrawable figure is 0 until the account may cash out, and
            # never more than the dashboard total. Stored as the balance, a
            # figure below the real total books the gap as new earnings on the
            # next good scrape: after a drop when a balance is on record, and
            # as a too-low starting point when none is. So it is kept only when
            # it is at least the last recorded balance; otherwise nothing is stored.
            if balance <= 0:
                return self._fallback_unusable(f"The API gave only the withdrawable balance, ${balance:.2f}")
            from app import database

            previous = await database.get_latest_balance(
                self.platform, **({"account_id": self.account_id} if self.account_id else {})
            )
            if previous is None:
                return self._fallback_unusable(
                    f"The API gave only the withdrawable balance, ${balance:.2f}, "
                    "and there is no earlier balance to check it against"
                )
            if balance < previous:
                return self._fallback_unusable(
                    f"The API gave only the withdrawable balance, ${balance:.2f}, "
                    f"below the last recorded balance of ${previous:.2f}"
                )

            return EarningsResult(
                platform=self.platform,
                balance=balance,
                currency="USD",
                # A WARNING, not an error: this reading is real and worth
                # storing. Reported as an error, the balance was discarded by
                # the collection loop and the user saw "collector failed" for a
                # collector that had just returned a correct number.
                warning="Withdrawable balance only (HTML scrape failed, using API fallback)",
            )
        except Exception as exc:
            base.log_failure(logger, "Bytelixir", exc)
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=base.describe_exception(exc),
                error_kind=base.classify_exception(exc),
            )
