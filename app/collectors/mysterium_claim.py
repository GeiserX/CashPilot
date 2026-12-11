"""MystNodes claim adapter: the monthly Rewards System pool (app/claim_adapters.py).

The terms of MystNodes were read on 2026-12-09 and do not forbid other access
(services/bandwidth/mysterium.yml, ``daily_reward.auto_claim``).
"""

from __future__ import annotations

import dataclasses
import math
from typing import Any

import httpx

from app.claim_adapters import Outcome, classify, exception_outcome, is_challenge, watch_for_challenge

#: Outcome.detail of a status read where the provider says this window was claimed.
STATUS_CLAIMED = "status claimed"
#: Outcome.detail when nothing waits: no status, or ``awarded`` with no amount.
NOT_AWARDED = "not awarded"
#: Outcome.detail for a status word this adapter does not know.
UNKNOWN_STATUS = "unknown status"
#: The status words read as "nothing waits yet".
NOT_AWARDED_STATUSES = frozenset({"", "awarded", "none", "pending", "not_awarded"})


class MysteriumClaimAdapter:
    """MystNodes Rewards System: last month's MYST, claimed on the Rewards page.

    The dashboard's own calls (my.mystnodes.com, read from its public JS on
    2026-12-09): GET /api/v2/reward-program/reward answers ``{status, amount}``
    with status ``awarded`` while a reward waits and ``claimed`` after; POST
    /api/v2/reward-program/reward/claim claims it and MystNodes sends the MYST
    to the wallet linked to the account. No wallet signature is involved. The
    login is the collector's (email and password in Settings).
    """

    slug = "mysterium"
    base_url = "https://my.mystnodes.com/api/v2"

    def __init__(self, collector: Any) -> None:
        self._collector = collector
        #: Claim POSTs sent so far, the one after a token refresh included.
        self._posts = 0

    async def close(self) -> None:
        await self._collector.close()

    async def _request(self, method: str, path: str) -> httpx.Response:
        collector = self._collector
        client = collector._get_client(timeout=30)
        hooks = client.event_hooks.get("response", [])
        if watch_for_challenge not in hooks:
            client.event_hooks = {**client.event_hooks, "response": [*hooks, watch_for_challenge]}
        headers = await collector._ensure_token(client)
        resp = await self._send(client, method, path, headers)
        if resp.status_code == 401 and not is_challenge(resp):
            await collector._refresh(client)
            headers = {"Authorization": f"Bearer {collector._access_token}"}
            resp = await self._send(client, method, path, headers)
        return resp

    async def _send(self, client: httpx.AsyncClient, method: str, path: str, headers: Any) -> httpx.Response:
        if method == "POST":
            # Counted before it goes: a POST that timed out may still have landed.
            self._posts += 1
        return await client.request(method, f"{self.base_url}{path}", headers=headers)

    async def status(self) -> Outcome:
        try:
            resp = await self._request("GET", "/reward-program/reward")
        except Exception as exc:  # noqa: BLE001 - every failure becomes an outcome code
            return exception_outcome(exc)
        if (failed := classify(resp)) is not None:
            return failed
        if not 200 <= resp.status_code < 300:
            # A redirect (the client does not follow them) is a sign-in or
            # maintenance page, never the reward's status.
            return Outcome("error", detail=f"HTTP {resp.status_code}")
        try:
            data = resp.json()
        except ValueError:
            return Outcome("error", detail="unexpected answer")
        if not isinstance(data, dict):
            return Outcome("not_due")
        status = str(data.get("status") or "").lower()
        if status == "claimed":
            return Outcome("not_due", detail=STATUS_CLAIMED)
        if status == "awarded":
            try:
                amount = float(data.get("amount") or 0)
            except (TypeError, ValueError, OverflowError):
                amount = math.nan
            if not math.isfinite(amount) or amount < 0:
                # No amount the claim log could keep: "Infinity", a negative,
                # a number past a float. Never a reason to press Claim.
                return Outcome("error", detail="unexpected answer")
            if amount > 0:
                return Outcome("due", amount=amount, currency="MYST")
        # Nothing awarded yet, or a status this code does not know: never a
        # reason to press Claim. The detail is a code written here, never the
        # provider's own word: the claim log is read by the whole household.
        return Outcome("not_due", detail=NOT_AWARDED if status in NOT_AWARDED_STATUSES else UNKNOWN_STATUS)

    async def claim(self) -> Outcome:
        outcome = await self._claim()
        # Every POST counts against the window's limit, the retry after a
        # refreshed token too (app/routers/claims.py, _attempt).
        return dataclasses.replace(outcome, posts=self._posts)

    async def _claim(self) -> Outcome:
        before = await self.status()
        if before.result != "due":
            return before
        try:
            resp = await self._request("POST", "/reward-program/reward/claim")
        except Exception as exc:  # noqa: BLE001
            return exception_outcome(exc)
        if (failed := classify(resp)) is not None:
            return failed
        claimed = Outcome("claimed", amount=before.amount, currency=before.currency)
        if not 200 <= resp.status_code < 300:
            # A redirect (the client does not follow them) is a sign-in page,
            # never a claim.
            return Outcome("error", detail=f"HTTP {resp.status_code}")
        # A real claim answers with the transaction hash. It is not kept: the
        # claim log holds no on-chain ids.
        try:
            data = resp.json()
        except ValueError:
            data = None
        if isinstance(data, dict) and isinstance(data.get("txHash"), str) and data["txHash"].strip():
            return claimed
        # Any other 2xx proves nothing. Ask the provider: only its own
        # "claimed" closes the window, so a reward is never written off unpaid.
        after = await self.status()
        if after.result == "not_due" and after.detail == STATUS_CLAIMED:
            return claimed
        if after.result in ("captcha", "rate_limited", "auth", "error"):
            # The confirmation read failed: its own outcome, so a captcha
            # pauses and a 429 keeps its Retry-After.
            return after
        return Outcome("error", detail="unexpected answer")
