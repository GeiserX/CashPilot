"""IdlePay earnings collector.

Signs in to the IdlePay dashboard with the account email and password, the
same way the dashboard's own page does, then reads the account overview.

The flow, as the dashboard runs it:

1. ``GET /auth/login`` sets the ``ipaycsrf`` cookie.
2. ``POST /api/auth/login`` with ``{"email", "password"}`` and that cookie's
   value in the ``X-CSRF-Token`` header. A wrong password answers 401
   ("Invalid email or password."), a missing header 400.
3. ``GET /api/overview`` answers the balance in millionths of a US dollar:
   ``{"balance": {"available", "estimated", "paid"}, "min_payout": 10000000}``.

The balance CashPilot records is ``available + estimated``: what is booked and
what today has earned so far. ``estimated`` moves into ``available`` when the
UTC day closes, so the sum does not jump at midnight, and a withdrawal lowers
it at once, which is what the payout detection looks for.
"""

from __future__ import annotations

import logging

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

APP_BASE = "https://app.idlepay.io"
CSRF_COOKIE = "ipaycsrf"
#: The overview reports amounts in millionths of a dollar (min_payout 10000000 is $10).
MICRO_USD = 1_000_000


class _ShapeError(ValueError):
    """IdlePay answered, but not in the shape this collector reads."""


class IdlePayCollector(BaseCollector):
    """Collect the IdlePay balance with the account email and password."""

    platform = "idlepay"

    def __init__(self, email: str, password: str) -> None:
        super().__init__()
        self._email = email.strip()
        self._password = password.strip()

    def _auth_error(self, message: str) -> EarningsResult:
        return EarningsResult(platform=self.platform, balance=0.0, error=message, error_kind=base.KIND_AUTH)

    async def _sign_in(self, client: httpx.AsyncClient) -> str | None:
        """Sign in and return the CSRF token, or None when IdlePay rejects the login."""
        page = await self._retry(lambda: client.get(f"{APP_BASE}/auth/login"))
        page.raise_for_status()
        token = client.cookies.get(CSRF_COOKIE)
        if not token:
            raise _ShapeError(f"IdlePay sent no {CSRF_COOKIE} cookie with its sign-in page")
        resp = await client.post(
            f"{APP_BASE}/api/auth/login",
            headers={"X-CSRF-Token": token},
            json={"email": self._email, "password": self._password},
        )
        if resp.status_code in (401, 403):
            return None
        resp.raise_for_status()
        return token

    async def collect(self) -> EarningsResult:
        """Fetch the current IdlePay balance."""
        if not self._email or not self._password:
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error="No credentials configured — enter the IdlePay email and password",
            )
        try:
            # A fresh cookie jar on every run: the session cookie lasts about a
            # week, and signing in again is one request, so nothing is cached.
            client = self._get_client(timeout=30)
            client.cookies.clear()
            token = await self._sign_in(client)
            if token is None:
                return self._auth_error("Invalid credentials — check the IdlePay email and password in Settings")

            resp = await self._retry(lambda: client.get(f"{APP_BASE}/api/overview", headers={"X-CSRF-Token": token}))
            if resp.status_code in (401, 403):
                return self._auth_error("IdlePay rejected the session — check the email and password in Settings")
            resp.raise_for_status()

            try:
                payload = resp.json()
            except ValueError as exc:
                raise _ShapeError("/api/overview did not answer JSON — the API shape may have changed") from exc
            balance = payload.get("balance") if isinstance(payload, dict) else None
            if not isinstance(balance, dict):
                raise _ShapeError("balance.available missing from /api/overview — the API shape may have changed")
            # Both parts are required numbers. A missing or null part would read
            # as 0 and store an understated balance as a success; 0 itself is valid.
            parts = []
            for key in ("available", "estimated"):
                value = balance.get(key)
                if isinstance(value, bool) or not isinstance(value, (int, float)):
                    raise _ShapeError(f"balance.{key} missing from /api/overview — the API shape may have changed")
                parts.append(float(value))
            micro = sum(parts)
            return EarningsResult(platform=self.platform, balance=round(micro / MICRO_USD, 4), currency="USD")
        except Exception as exc:
            base.log_failure(logger, "IdlePay", exc)
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=base.describe_exception(exc),
                error_kind=base.KIND_SHAPE if isinstance(exc, _ShapeError) else base.classify_exception(exc),
            )
