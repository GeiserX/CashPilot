"""Bitping earnings collector.

Authenticates via email/password and fetches earnings from the
Bitping nodes API.
"""

from __future__ import annotations

import logging

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

API_BASE = "https://nodes.bitping.com"


class BitpingCollector(BaseCollector):
    """Collect earnings from Bitping's API."""

    platform = "bitping"

    def __init__(self, email: str, password: str) -> None:
        super().__init__()
        self.email = email
        self.password = password
        self._token: str | None = None

    async def _authenticate(self, client: httpx.AsyncClient) -> str:
        """Obtain JWT token via email/password login."""
        resp = await client.post(
            f"{API_BASE}/auth/login",
            json={"email": self.email, "password": self.password},
        )
        resp.raise_for_status()
        # Token comes as HttpOnly cookie named "token"
        token = ""
        for name, value in client.cookies.items():
            if name == "token":
                token = value
                break
        # Also check response body
        if not token:
            data = resp.json()
            token = data.get("token", "")
        if not token:
            raise ValueError("No token in Bitping login response")
        return token

    async def collect(self) -> EarningsResult:
        """Fetch current Bitping earnings."""
        try:
            client = self._get_client(timeout=30)
            if not self._token:
                self._token = await self._authenticate(client)

            headers = {"Authorization": f"Bearer {self._token}"}

            async def _fetch_balance() -> httpx.Response:
                return await client.get(
                    f"{API_BASE}/api/v2/payouts/earnings",
                    headers=headers,
                )

            resp = await self._retry(_fetch_balance)

            if resp.status_code == 401:
                self._token = await self._authenticate(client)
                headers = {"Authorization": f"Bearer {self._token}"}
                resp = await self._retry(_fetch_balance)

            resp.raise_for_status()
            data = resp.json()

            raw = data.get("usdEarnings") if isinstance(data, dict) else None
            if raw is None or isinstance(raw, bool):
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="usdEarnings field missing — API shape may have changed",
                    error_kind=base.KIND_SHAPE,
                )
            try:
                balance = float(raw)
            except (TypeError, ValueError) as exc:
                raise base.ShapeError("usdEarnings field invalid — API shape may have changed") from exc

            return EarningsResult(
                platform=self.platform,
                balance=round(balance, 4),
                currency="USD",
            )
        except Exception as exc:
            base.log_failure(logger, "Bitping", exc)
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=base.describe_exception(exc),
                error_kind=base.classify_exception(exc),
            )
