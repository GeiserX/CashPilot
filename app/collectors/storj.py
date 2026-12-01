"""Storj storagenode earnings collector.

Fetches estimated payout from the local storagenode API (port 14002), from one
node or from several listed with commas, summed into one reading.
No authentication required — the API is only accessible on localhost.
"""

from __future__ import annotations

import logging
from datetime import UTC, datetime, timedelta
from typing import Any

import httpx

from app.collectors import base
from app.collectors.base import BaseCollector, EarningsResult

logger = logging.getLogger(__name__)

DEFAULT_API_URL = "http://localhost:14002"

#: A zero-value Go time.Time — the node has NEVER been successfully pinged.
#: The Aug 2026 incident node carried this for four months while its dashboard
#: looked healthy: satellites were dialling a stale advertised IP the whole time.
_NEVER_PINGED_PREFIX = "0001-01-01"

#: Satellites ping the node on every contact cycle (well under an hour in
#: practice — a freshly fixed node was pinged within two minutes). Three hours
#: keeps maintenance pauses and satellite-side slowness from crying wolf while
#: still catching a real reachability loss the same day it starts.
_PINGED_STALE_AFTER = timedelta(hours=3)


def _parse_node_time(raw: Any) -> datetime | None:
    """A Go-marshalled timestamp as an aware datetime, or None (no claim).

    The node emits RFC 3339 with nanosecond fractions and either Z or a local
    offset; fromisoformat handles all observed forms. A naive result is read
    as UTC rather than discarded — Go only omits the offset for UTC.

    A bare DATE is refused: fromisoformat reads "2026-08-10" as midnight,
    which would fabricate a stale-looking timestamp out of a value that never
    claimed a time. Go's time.Time marshalling always emits a time component,
    so anything without one is not a node timestamp.
    """
    text = str(raw or "")
    if "T" not in text:
        return None
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        return None
    return parsed if parsed.tzinfo else parsed.replace(tzinfo=UTC)


class StorjCollector(BaseCollector):
    """Collect earnings from a Storj storagenode's local API."""

    platform = "storj"

    def __init__(self, api_url: str = DEFAULT_API_URL) -> None:
        super().__init__()
        # One Storj wallet often has several nodes, one per disk or per site,
        # and each node's dashboard knows only its own payout. A comma-separated
        # list is read node by node and summed into one reading. A URL listed
        # twice is read once, or that node's earnings would count double.
        urls = [u.strip().rstrip("/") for u in (api_url or "").split(",")]
        self.api_urls = list(dict.fromkeys(u for u in urls if u)) or [DEFAULT_API_URL]
        self.api_url = self.api_urls[0]

    async def collect(self) -> EarningsResult:
        """Fetch the estimated payout of every configured node and add them up.

        Any node that fails fails the whole reading, naming that node. A sum
        without it would be stored as a real balance that dropped, which looks
        like a payout, and the next full reading would book that node's whole
        month as a sudden gain.
        """
        several = len(self.api_urls) > 1
        total = 0.0
        warnings: list[str] = []
        for url in self.api_urls:
            try:
                client = self._get_client(timeout=15)
                balance = await self._one(client, url)
                # The balance can keep ticking (held amount, storage income)
                # while satellites cannot reach the node at all, so a healthy
                # collection is exactly when a reachability caveat is needed.
                warning = await self._reachability_warning(client, url)
            except httpx.ConnectError:
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error=(
                        "Storagenode API not reachable at "
                        f"{url} — if running in Docker, use "
                        "the node's LAN IP instead of localhost "
                        "(e.g. http://192.168.1.x:14002)"
                    ),
                )
            except Exception as exc:
                base.log_failure(logger, "Storj", exc)
                error = base.describe_exception(exc)
                return EarningsResult(
                    platform=self.platform,
                    balance=0.0,
                    error=f"Storagenode at {url}: {error}" if several else error,
                    error_kind=base.classify_exception(exc),
                )
            total += balance
            if warning:
                warnings.append(f"Node {url}: {warning}" if several else warning)

        return EarningsResult(
            platform=self.platform,
            balance=round(total, 4),
            currency="USD",
            warning=" ".join(warnings) or None,
        )

    async def _one(self, client: httpx.AsyncClient, url: str) -> float:
        """One node's estimated payout this month, in USD. Raises on any failure."""
        resp = await self._retry(lambda: client.get(f"{url}/api/sno/estimated-payout"))

        if resp.status_code == 404:
            # Older storagenode versions use different endpoint
            resp = await client.get(f"{url}/api/sno")

        resp.raise_for_status()
        data = resp.json()

        # estimated-payout endpoint returns cents
        if "currentMonth" in data:
            # Payout values are in cents (integer)
            # Absent keys are a SHAPE CHANGE, not zero earnings.
            #
            # Three .get(name, 0) defaults summed to a confident 0.00 when
            # storagenode renamed its payout sub-fields, and that zero was
            # recorded as a real balance. Because it is a DROP from the
            # previous reading, _detect_payout then asked the user to
            # confirm a payout of their entire balance that never happened
            # — and a confirmed payout is permanent.
            #
            # The ValueError below is unreachable once currentMonth exists,
            # so this branch has to do its own shape check.
            month = data["currentMonth"]
            known = [k for k in ("egressBandwidthPayout", "egressRepairAuditPayout", "diskSpacePayout") if k in month]
            if not known:
                raise base.ShapeError(
                    "storagenode currentMonth has no known payout field "
                    f"(saw: {sorted(month)[:6]}) — the API shape may have changed"
                )
            payout_cents = sum(month.get(k, 0) for k in known)
            balance = payout_cents / 100.0
        elif "estimatedPayout" in data:
            balance = data["estimatedPayout"] / 100.0
        elif "currentMonthExpectations" in data:
            balance = data["currentMonthExpectations"] / 100.0
        else:
            raise base.ShapeError("Unrecognized storagenode API response shape — no known payout field found")
        return round(balance, 4)

    async def _reachability_warning(self, client: httpx.AsyncClient, url: str) -> str | None:
        """Can satellites actually reach this node? None is 'nothing to report'.

        The dashboard's /api/sno/ states it directly: ``lastPinged`` is the
        last time any satellite successfully dialled the node back, and
        ``quicStatus`` whether UDP 28967 got through. A node can be green in
        every other way — container healthy, balance moving — while both of
        these say the network cannot reach it (the Aug 2026 stale-ADDRESS
        incident ran ~40 failed dial-backs an hour for days, invisible).

        Every failure of this PROBE returns None: reachability is a bonus
        reading on top of a successful collection, and inventing a verdict
        from a probe that itself failed would be the same false confidence
        this exists to remove.
        """
        try:
            # A shorter deadline than the collection's own 15s: a stalling
            # dashboard must not be able to double the cost of the reading
            # this probe merely decorates.
            resp = await client.get(f"{url}/api/sno/", timeout=5)
            resp.raise_for_status()
            data = resp.json()
        except Exception as exc:
            # Debug, not warning: silence is the right product behaviour, but
            # with no line at all a probe that never fires (wrong path, shape
            # change) is indistinguishable from a healthy node — the same
            # invisibility class this feature exists to end.
            logger.debug("Storj reachability probe unavailable: %s", exc)
            return None
        if not isinstance(data, dict):
            return None

        notes: list[str] = []
        raw_pinged = data.get("lastPinged")
        pinged_at = _parse_node_time(raw_pinged)
        # A node started seconds ago legitimately carries the zero-value
        # lastPinged — satellites have not had a chance yet. Warning then
        # would make the user's FIRST reading of a healthy new node an
        # unreachability alert, teaching them to ignore the one notice that
        # matters. An absent/unparseable startedAt reads as not-young, so the
        # behaviour degrades to the warning, never to silence.
        started_at = _parse_node_time(data.get("startedAt"))
        node_is_young = started_at is not None and datetime.now(UTC) - started_at < timedelta(minutes=15)
        if node_is_young:
            logger.debug("Storj node started %s — too young to judge dial-backs", started_at)
        elif str(raw_pinged or "").startswith(_NEVER_PINGED_PREFIX):
            notes.append(
                "No satellite has EVER successfully reached this node — it is being "
                "counted offline. Check that the advertised ADDRESS matches your current "
                "public IP (prefer a DDNS hostname) and that port 28967 TCP+UDP is forwarded."
            )
        elif pinged_at is not None and datetime.now(UTC) - pinged_at > _PINGED_STALE_AFTER:
            hours = (datetime.now(UTC) - pinged_at).total_seconds() / 3600
            notes.append(
                f"No satellite has reached this node for {hours:.0f}h (last ping "
                f"{pinged_at.isoformat(timespec='seconds')}) — it is being counted offline. "
                "Check the advertised ADDRESS and that port 28967 TCP+UDP is forwarded."
            )
        # An absent or unparseable lastPinged is deliberately silent: this is a
        # bonus probe, and "cannot tell" must never read as "unreachable".

        # Only the one value we have SEEN mean broken. "Refreshing" appears
        # briefly at startup and warning on anything != OK would cry wolf.
        if data.get("quicStatus") == "Misconfigured":
            notes.append(
                "QUIC is misconfigured: UDP on port 28967 is not reaching the node. "
                "TCP transfers still work, but forward UDP 28967 too for full performance."
            )
        return " ".join(notes) or None
