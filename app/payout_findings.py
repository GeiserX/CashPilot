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
  that arrived minutes ago must not leave the warning up.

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
    ends the stretch, however good the days before it look.
    """
    out: list[payout_reconcile.Observation] = []
    for row in sorted(rows, key=lambda r: str(r.get("date")), reverse=True):
        if row.get("payout_address") != address or row.get("daily_low") is None:
            break
        try:
            amount = Decimal(str(row["daily_low"]))
        except (InvalidOperation, KeyError, TypeError):
            break
        if not amount.is_finite():
            break
        out.append(payout_reconcile.Observation(day=str(row["date"]), amount=amount, currency=row.get("currency")))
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


async def finding(entry: dict[str, Any], receipt: dict[str, Any] | None, today: date) -> dict[str, Any] | None:
    """The overdue warning for one registry row, or None."""
    address, chain = entry.get("address"), entry.get("chain")
    if not address or not chain or not receipt:
        return None
    # Only a confirmed "nothing ever arrived", about this very address.
    if receipt.get("address") != address or receipt.get("state") != payout_receipts.KNOWN:
        return None
    if receipt.get("arrived") is not False:
        return None
    terms = terms_for(catalog.get_service(entry.get("slug") or ""))
    if terms is None:
        return None
    rows = await database.get_server_daily_lows(entry["slug"], days=HISTORY_DAYS)
    observations = _observations(rows, payout_receipts.normalise(chain, address))
    if not observations or not _recent(_newest_day(rows), today):
        return None
    verdict = payout_reconcile.reconcile(address=address, observations=observations, receipts=[], terms=terms)
    if not verdict["is_finding"]:
        return None
    again = await payout_receipts.receipts(chain, address, fresh=True)
    if again.get("state") != payout_receipts.KNOWN or again.get("arrived") is not False:
        return None
    return {
        "address": address,
        "held_days": verdict["held_days"],
        "minimum": str(terms.minimum),
        "currency": terms.currency,
    }


async def for_entries(
    entries: list[dict[str, Any]], receipts: dict[str, dict[str, Any]], today: date | None = None
) -> dict[str, dict[str, Any]]:
    """slug -> the overdue warning, only for the rows that have one.

    A failure here loses the warnings, never the receipts beside them.
    """
    today = today or datetime.now(UTC).date()
    out: dict[str, dict[str, Any]] = {}
    for entry in entries:
        slug = entry.get("slug")
        if not slug:
            continue
        try:
            found = await finding(entry, receipts.get(slug), today)
        except Exception as exc:  # noqa: BLE001 - no warning is the safe answer
            logger.warning("Could not judge the payouts of %s: %s", slug, type(exc).__name__)
            continue
        if found:
            out[slug] = found
    return out
