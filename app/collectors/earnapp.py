"""EarnApp earnings collector.

Authenticates via cookie-based session (Bright Data) and fetches the
current balance from the EarnApp dashboard API.
"""

from __future__ import annotations

import logging

import httpx  # noqa: F401 — needed for test patching

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

API_BASE = "https://earnapp.com/dashboard/api"


class EarnAppCollector(BaseCollector):
    """Collect earnings from EarnApp's dashboard API."""

    platform = "earnapp"
    _API_VERSION = "1.627.783"

    def __init__(self, oauth_token: str, brd_sess_id: str = "") -> None:
        super().__init__()
        self.oauth_token = oauth_token
        self.brd_sess_id = brd_sess_id

    async def _unlinked(self, client, headers: dict, params: dict) -> list[str] | None:
        """Deployed node UUIDs missing from the account's device list.

        None when there is nothing to check or the list cannot be read: a
        failed lookup must never claim a node is unlinked.
        """
        if not self.device_ids:
            return None
        try:
            resp = await client.get(f"{API_BASE}/devices", headers=headers, params=params)
            resp.raise_for_status()
            devices = resp.json()
            linked = {d["uuid"] for d in devices}
        except Exception as exc:
            logger.debug("EarnApp device list unreadable: %s", exc)
            return None
        return sorted(self.device_ids - linked)

    async def collect(self) -> EarningsResult:
        """Fetch current EarnApp balance."""
        try:
            cookies = {
                "auth": "1",
                "auth-method": "google",
                "oauth-refresh-token": self.oauth_token,
            }
            if self.brd_sess_id:
                cookies["brd_sess_id"] = self.brd_sess_id

            api_params = {"appid": "earnapp", "version": self._API_VERSION}
            client = self._get_client(timeout=30, cookies=cookies)

            # Step 1: Rotate XSRF token
            await client.get(
                f"{API_BASE}/sec/rotate_xsrf",
                params=api_params,
            )
            xsrf_token = ""
            for cookie_name, cookie_value in client.cookies.items():
                if cookie_name == "xsrf-token":
                    xsrf_token = cookie_value
                    break

            # Step 2: Fetch balance
            headers = {
                "X-Requested-With": "XMLHttpRequest",
            }
            if xsrf_token:
                headers["xsrf-token"] = xsrf_token

            async def _fetch_balance():
                resp = await client.get(
                    f"{API_BASE}/money",
                    headers=headers,
                    params=api_params,
                )

                if resp.status_code in (401, 403):
                    return resp

                resp.raise_for_status()
                return resp

            resp = await self._retry(_fetch_balance)

            if resp.status_code in (401, 403):
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="Authentication failed — check OAuth token and session cookie",
                    error_kind=base.KIND_AUTH,
                )

            data = resp.json()
            if not isinstance(data, dict):
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="EarnApp response is not a JSON object — API shape may have changed",
                    error_kind=base.KIND_SHAPE,
                )

            if "error" in data:
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    # {"error": null} is still an error, not a $0 success.
                    error=str(data["error"] or "EarnApp returned an error with no message"),
                )

            raw = data.get("balance")
            if raw is None or isinstance(raw, bool):
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error="balance field missing — API shape may have changed",
                    error_kind=base.KIND_SHAPE,
                )
            try:
                balance = float(raw)
            except (TypeError, ValueError) as exc:
                raise base.ShapeError("balance field invalid — API shape may have changed") from exc

            return EarningsResult(
                platform=self.platform,
                balance=round(balance, 4),
                currency="USD",
                unlinked_devices=await self._unlinked(client, headers, api_params),
            )
        except Exception as exc:
            base.log_failure(logger, "EarnApp", exc)
            return EarningsResult(
                platform=self.platform,
                balance=0.0,
                error=base.describe_exception(exc),
                error_kind=base.classify_exception(exc),
            )
