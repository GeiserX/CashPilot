"""The one payout warning CashPilot gives: a payout that looks overdue (CashPilot-ftrt).

Built on ``payout_receipts`` (what ever arrived at an address) and
``payout_reconcile`` (when silence at the address means something). This module
only gathers inputs that are sound, and refuses everything else:

* receipts must be a confirmed "nothing ever arrived" for the row's address;
* the catalog must say the service pays by itself once the balance passes a
  minimum the user cannot change (``cashout.min_fixed``), and the balance must
  be for one payee, not a sum of nodes;
* the balance history must be this server's own readings, each stored with the
  very address it was read for and the day's lowest value. The run is read back
  from the NEWEST reading, so a newer day read for another address, in another
  unit or without a low ends it;
* the newest reading must be from today or yesterday, so the warning describes
  now, not a past the service may have settled since;
* just before it is shown, the address is read again past the cache: a payout
  that arrived minutes ago must not leave the warning up. That newer answer
  replaces the row's receipt, so the row never says "nothing arrived" beside a
  payout the re-read saw. If a collection changed the readings meanwhile, the
  warning is dropped: it would stand on readings that are no longer there.

When any input is missing, there is no warning: never a guess.
"""

from __future__ import annotations

import logging
from datetime import UTC, date, datetime, timedelta
from decimal import Decimal, InvalidOperation
from typing import Any

from app import catalog, database, payout_receipts, payout_reconcile

logger = logging.getLogger(__name__)

#: Days of history read. Longer than any run needs, short enough to stay cheap.
HISTORY_DAYS = 90


def terms_for(service: dict[str, Any] | None) -> payout_reconcile.PayoutTerms | None:
    """What the catalog says about when ``service`` pays, or None when it cannot say.

    None unless the minimum is the payee's own fixed threshold: a pool whose
    minimum is only the lowest of a choice may owe nothing at that balance.
    """
    if not service:
        return None
    cashout = service.get("cashout") or {}
    if cashout.get("min_fixed") is not True:
        return None
    raw = cashout.get("min_amount")
    if isinstance(raw, bool) or not isinstance(raw, (int, float)):
        return None
    try:
        minimum = Decimal(str(raw))
    except InvalidOperation:
        return None
    if not minimum.is_finite() or minimum <= 0:
        return None
    currency = str(cashout.get("currency") or "").strip().upper() or None
    per_node = bool((service.get("collector") or {}).get("per_node_earnings"))
    return payout_reconcile.PayoutTerms(
        automatic=cashout.get("method") == "auto",
        minimum=minimum,
        currency=currency,
        single_payee=not per_node,
    )


def _observations(rows: list[dict[str, Any]], address: str) -> list[payout_reconcile.Observation]:
    """The newest unbroken stretch of days read for ``address`` with a known low.

    Walked back from the newest day: the first day that is not such a reading
    ends the stretch, however good the days before it look. So does a day
    whose stored low and last balance contradict each other, and a drop
    between one day's last reading and the next day's low: the balance only
    grows until money leaves, so the week starts after such a drop.
    """
    out: list[payout_reconcile.Observation] = []
    newer_low: Decimal | None = None
    for row in sorted(rows, key=lambda r: str(r.get("date")), reverse=True):
        if row.get("payout_address") != address or row.get("daily_low") is None:
            break
        try:
            amount = Decimal(str(row["daily_low"]))
            last = Decimal(str(row["balance"]))
        except (InvalidOperation, KeyError, TypeError):
            break
        # A day's last balance below its own low cannot come from this
        # writer: an older CashPilot (after a downgrade) wrote that day
        # without updating its low, so the low is not known.
        if not amount.is_finite() or not last.is_finite() or last < amount:
            break
        if newer_low is not None and newer_low < last:
            break
        newer_low = amount
        out.append(
            payout_reconcile.Observation(
                day=str(row["date"]),
                amount=amount,
                currency=row.get("currency"),
                closing_amount=last,
            )
        )
    return out[::-1]


def _newest_day(rows: list[dict[str, Any]]) -> str | None:
    days = [str(r.get("date")) for r in rows if r.get("date")]
    return max(days) if days else None


def _recent(day: str | None, today: date) -> bool:
    """True when ``day`` is today or yesterday (UTC)."""
    try:
        newest = date.fromisoformat(day or "")
    except ValueError:
        return False
    return today - timedelta(days=1) <= newest <= today


async def finding(
    entry: dict[str, Any], receipt: dict[str, Any] | None, today: date
) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
    """(the overdue warning for one registry row or None, the fresher receipt or None).

    The fresher receipt is the re-read made just before a warning, when it got
    an answer; it is newer than ``receipt`` and must replace it. A re-read that
    failed replaces nothing.
    """
    address, chain = entry.get("address"), entry.get("chain")
    if not address or not chain or not receipt:
        return None, None
    # Only a confirmed "nothing ever arrived", about this very address.
    if receipt.get("address") != address or receipt.get("state") != payout_receipts.KNOWN:
        return None, None
    if receipt.get("arrived") is not False:
        return None, None
    terms = terms_for(catalog.get_service(entry.get("slug") or ""))
    if terms is None:
        return None, None
    rows = await database.get_server_daily_lows(entry["slug"], days=HISTORY_DAYS)
    observations = _observations(rows, payout_receipts.normalise(chain, address))
    if not observations or not _recent(_newest_day(rows), today):
        return None, None
    verdict = payout_reconcile.reconcile(address=address, observations=observations, receipts=[], terms=terms)
    if not verdict["is_finding"]:
        return None, None
    again = await payout_receipts.receipts(chain, address, fresh=True)
    if again.get("state") != payout_receipts.KNOWN:
        # The re-read failed: no warning, but the cached answer stands. A
        # failure is not newer knowledge about the address.
        return None, None
    if again.get("arrived") is not False:
        return None, again
    if await database.get_server_daily_lows(entry["slug"], days=HISTORY_DAYS) != rows:
        return None, again
    return {
        "address": address,
        "held_days": verdict["held_days"],
        "minimum": str(terms.minimum),
        "currency": terms.currency,
    }, again


async def for_entries(
    entries: list[dict[str, Any]], receipts: dict[str, dict[str, Any]], today: date | None = None
) -> dict[str, dict[str, Any]]:
    """slug -> the overdue warning, only for the rows that have one.

    Also writes each re-read made on the way into ``receipts``, so the caller
    sends the newest answer for every row. A failure here loses the warnings,
    never the receipts beside them.
    """
    today = today or datetime.now(UTC).date()
    out: dict[str, dict[str, Any]] = {}
    for entry in entries:
        slug = entry.get("slug")
        if not slug:
            continue
        try:
            found, fresher = await finding(entry, receipts.get(slug), today)
        except Exception as exc:  # noqa: BLE001 - no warning is the safe answer
            logger.warning("Could not judge the payouts of %s: %s", slug, type(exc).__name__)
            continue
        if fresher is not None:
            # Shaped like payout_receipts.for_entries: the page shows an answer
            # only beside the address it is about.
            receipts[slug] = {**fresher, "address": entry.get("address")}
        if found:
            out[slug] = found
    return out
