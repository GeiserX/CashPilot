"""Payouts, and the two numbers people actually want (CashPilot-1og).

The earnings table stores balance SNAPSHOTS, so a payout is invisible: the
balance simply drops. Two consequences, and both of them mislead.

First, one number is doing two jobs. "Earned" goes DOWN when you get paid, which
is the opposite of what the word means. Lifetime earned and current balance are
different questions — *how much has this ever made me* and *how much is sitting
there waiting* — and neither is answerable while they are conflated.

Second, and more demotivating: nobody can see how far away the payout is. A USD
20 minimum can be two or three months on a single device, and not knowing that
is what makes people quit before they ever cash out. Telling them "43 days at
your current rate" is a small feature that answers the biggest open question in
this category.

Two rules run through everything below:

* **Never auto-confirm a payout.** A balance falls for reasons that are not a
  payout: a provider correction, a reversed fraud check, a lost session that
  resets a counter. Recording an unconfirmed guess as income permanently
  corrupts lifetime-earned, and the user cannot tell it happened. So a drop is
  reported as PROBABLE and waits for a human.
* **Refuse to project rather than project badly.** A confident wrong date is
  worse than "not enough data yet", because the user plans around it. Zero rate,
  falling rate, and too little history are three different honest answers, not
  three ways of saying zero.
"""

from __future__ import annotations

import math
from datetime import date
from decimal import Decimal
from typing import Any

from app.i18n import t

# Minimum history before a trailing rate means anything. Below this a single
# good day sets the projection, and the number swings wildly day to day.
MIN_DAYS_FOR_PROJECTION = 3

# Beyond this a projection stops being information. "Four years" is not a plan,
# and rendering a precise date that far out invites belief it does not deserve.
MAX_PROJECTION_DAYS = 365

# Verdicts for a projection.
REACHED = "reached"
PROJECTED = "projected"
NOT_ENOUGH_DATA = "not_enough_data"
NOT_EARNING = "not_earning"
TOO_FAR = "too_far"
NO_THRESHOLD = "no_threshold"
NO_MINIMUM_REQUIRED = "no_minimum_required"


def min_payout(service: dict[str, Any] | None, *, after_first: bool = False) -> float | None:
    """The provider's minimum cashout.

    Three-valued, for the same reason as every other threshold in this project:

    * a positive number is a real minimum;
    * ``0.0`` is a documented "no minimum, cash out any amount" — a real answer,
      which at least one catalogued service actually declares;
    * ``None`` means undocumented, or a value that does not parse.

    Collapsing 0 into None would tell a user with no minimum that there is
    nothing to count down to, when the truth is the opposite: they can cash out
    right now.
    """
    if not service:
        return None
    cashout = service.get("cashout") or {}
    raw = cashout.get("min_after_first") if after_first else None
    if raw is None:
        raw = cashout.get("min_amount")
    if raw is None:
        return None
    try:
        value = float(raw)
    except (TypeError, ValueError):
        return None
    if value < 0:
        return None
    return value


def min_payout_currency(service: dict[str, Any] | None) -> str | None:
    """The unit ``min_payout`` is expressed in, straight from the catalog."""
    if not service:
        return None
    raw = (service.get("cashout") or {}).get("currency")
    text = str(raw or "").strip().upper()
    return text or None


def min_payout_in(service: dict[str, Any] | None, currency: str | None, *, after_first: bool = False) -> float | None:
    """The provider's minimum, expressed in ``currency``.

    The minimum is declared in whatever unit the provider cashes out in, and the
    balance is recorded in whatever unit the collector reports. For thirteen of
    the fifteen collectors those agree, which is why nothing noticed. For Storj
    the collector reports USD (its API gives cents) while the catalog declares
    ``currency: STORJ, min_amount: 4.0``, and for anyone-protocol it is USD
    against ANYONE — so a $3.50 balance was compared against 4 STORJ as though
    the two were the same number, and the card told the user they had "0.50 to
    go" toward a threshold in a different unit entirely.

    ``None`` when the minimum is undocumented, when either unit is unknown, or
    when no rate is available. Unknown is not zero and not "eligible": a guess
    here sends someone to a withdrawal page that refuses them.
    """
    minimum = min_payout(service, after_first=after_first)
    if minimum is None:
        return None
    declared = min_payout_currency(service)
    target = str(currency or "").strip().upper()
    # No declared unit is the common case — most catalog entries omit it because
    # the provider pays in the same unit the collector reports. Taking the
    # minimum at face value is what the code already did, and is right whenever
    # the two agree; there is nothing better available when one is unstated.
    if not declared or not target or declared == target:
        return minimum
    if minimum == 0:
        # A documented "no minimum" is unit-free: zero of anything is zero.
        return 0.0

    # Imported here, not at module scope: this module is otherwise pure and is
    # imported by tests that must not reach for a rate table.
    from app import exchange_rates

    in_usd = minimum if declared == "USD" else exchange_rates.to_usd(minimum, declared)
    if in_usd is None:
        return None
    if target == "USD":
        return in_usd
    # The inverse is DERIVED from to_usd rather than taken from from_usd, for
    # two reasons. from_usd is deliberately fiat-only ("a USD figure has no
    # meaningful expression in a provider's token"), which is right for
    # displaying earnings but wrong here: expressing a threshold in the token
    # the balance is counted in is exactly the comparison the card needs. And
    # deriving it means the direction cannot be inverted by mistake — one unit
    # of the target is worth `unit_in_usd`, so a USD figure is that many units.
    unit_in_usd = exchange_rates.to_usd(1.0, target)
    if not unit_in_usd:
        return None
    return in_usd / unit_in_usd


def meets_minimum(balance: float, minimum: float, *, exclusive: bool = False) -> bool:
    return balance > minimum if exclusive else balance >= minimum


def cashout_eligibility(
    balance: float,
    service: dict[str, Any] | None,
    currency: str | None,
    *,
    after_first: bool = False,
) -> tuple[bool | None, float | None]:
    """Eligibility and the threshold in the balance unit, given known payout history."""
    cashout = (service or {}).get("cashout") or {}
    minimum = min_payout_in(service, currency, after_first=after_first)
    if not cashout:
        return False, minimum
    if minimum is None:
        return None, minimum
    exclusive = cashout.get("min_exclusive") is True
    if balance > 0 and meets_minimum(balance, minimum, exclusive=exclusive):
        return True, minimum
    if not after_first and cashout.get("min_after_first") is not None:
        later_minimum = min_payout_in(service, currency, after_first=True)
        if later_minimum is not None and meets_minimum(balance, later_minimum, exclusive=exclusive):
            return None, minimum
    return False, minimum


def payout_currency(service: dict[str, Any], currency: str) -> str:
    """Resolve a retired ticker for this service without converting its value."""
    cashout = service.get("cashout") or {}
    declared = min_payout_currency(service)
    if declared and currency.upper() in (cashout.get("currency_aliases") or ()):
        return declared
    return currency


def balance_change(previous: float, current: float) -> float:
    """Return the signed balance change at piconero precision."""
    if math.isfinite(previous) and math.isfinite(current):
        # Stored balances are floats. Decimal subtraction keeps exact threshold
        # comparisons consistent for drops and recoveries.
        return round(float(Decimal(str(current)) - Decimal(str(previous))), 12)
    return current - previous


def looks_like_payout(previous: float, current: float, threshold: float | None, *, exclusive: bool = False) -> bool:
    """Did this balance fall far enough to look like a cashout?

    Requires a documented threshold. Guessing one — say, "any drop over 20%" —
    would fire on every provider correction and train the user to dismiss the
    prompt, which is worse than never asking.
    """
    # A zero minimum cannot drive detection: every drop of any size would
    # qualify, so the prompt would fire on ordinary provider noise and train the
    # user to dismiss it.
    if not threshold:
        return False
    # Earnings since the withdrawal can make the observed drop smaller than
    # the amount paid out. A strict eligibility threshold is still inclusive
    # when we use it to look for a probable drop.
    return -balance_change(previous, current) >= threshold


def format_amount(value: float, currency: str | None = None) -> str:
    """A balance or payout as text, without dropping a coin's small units.

    Fiat keeps two decimals. Anything else (BTC, XMR, a provider's token) shows
    at least eight decimals (one satoshi), and more for a small amount so that
    eight significant digits show, up to twelve (one piconero). Trailing zeros
    are trimmed back to two. Two decimals turned a 0.01599128 BTC payout into
    "0.02" and 0.000613902892 XMR into "0.00"; a flat eight still showed
    0.000000004 as "0.00". A missing currency is USD, the same default the
    dashboard uses. formatAmount in app.js applies the same rule.
    """
    # Imported here, not at module scope, for the same reason as min_payout_in.
    from app import exchange_rates

    if exchange_rates.is_fiat(currency):
        return f"{value:.2f}"
    value = float(value)
    places = 8
    if value and math.isfinite(value):
        places = min(12, max(8, 7 - math.floor(math.log10(abs(value)))))
    whole, _, decimals = f"{value:.{places}f}".partition(".")
    return f"{whole}.{decimals.rstrip('0').ljust(2, '0')}"


def detect(
    previous: float,
    current: float,
    service: dict[str, Any] | None,
    currency: str | None = None,
    threshold: float | None = None,
) -> dict[str, Any] | None:
    """A PROBABLE payout, or None. Never a confirmed one.

    The amount recorded is the size of the drop, which is what a payout of this
    balance would have been. If the user rejects it, nothing is recorded at all.
    ``currency`` is the unit the balance is recorded in; it only decides how
    the reason text writes the numbers. ``threshold`` is the provider's own
    minimum for this reading, in ``currency``, when the collector reported one;
    it replaces the catalog's.
    """
    threshold_unit = currency
    if threshold is None:
        # A payout outside CashPilot may have unlocked the lower tier already.
        threshold = min_payout(service, after_first=True)
        threshold_unit = min_payout_currency(service) or currency
    if not looks_like_payout(previous, current, threshold):
        return None
    amount = -balance_change(previous, current)
    return {
        "platform": service.get("slug") if service else None,
        "amount": amount,
        "confirmed": False,
        "reason": t(
            "alert.payout.reason",
            amount=format_amount(amount, currency),
            threshold=format_amount(threshold, threshold_unit),
        ),
    }


def lifetime_earned(current_balance: float, confirmed_payouts: list[dict[str, Any]] | None) -> float:
    """Everything this platform has ever produced.

    Only CONFIRMED payouts count. Including probable ones would let a single
    misread drop inflate lifetime earnings forever, silently.
    """
    total = float(current_balance or 0.0)
    for payout in confirmed_payouts or []:
        if payout.get("confirmed"):
            total += float(payout.get("amount") or 0.0)
    # Twelve, like the payout amount itself: six showed 0.00512345 BTC as 0.005123.
    return round(total, 12)


def daily_rate(history: list[dict[str, Any]] | None) -> float | None:
    """Average gain per day from a balance series, or None if unknowable.

    Each entry needs ``balance``. Negative steps are treated as payouts and
    skipped rather than subtracted — otherwise a cashout would read as a month
    of negative earnings and drag the projection into nonsense.
    """
    points = [p for p in (history or []) if p.get("balance") is not None]
    if len(points) < MIN_DAYS_FOR_PROJECTION:
        return None

    gained = 0.0
    for older, newer in zip(points, points[1:], strict=False):
        # The running total when both carry one (issue #488): a node's
        # settlement drops the balance, and skipping that step would drop a
        # whole day of earnings from the rate with it.
        if older.get("currency") != newer.get("currency"):
            continue
        if "gain" in newer:
            step = float(newer["gain"])
        elif older.get("earned") is not None and newer.get("earned") is not None:
            step = float(newer["earned"]) - float(older["earned"])
        else:
            step = float(newer["balance"]) - float(older["balance"])
        if step > 0:
            gained += step

    # Divide by ELAPSED CALENDAR DAYS, not by the number of readings. A day the
    # collector failed produces no row at all, so counting intervals treats a
    # ten-day gap as one day and inflates the rate by that factor — which then
    # tells the user their payout is ten times nearer than it is.
    days = _elapsed_days(points)
    return gained / days if days and days > 0 else None


def _elapsed_days(points: list[dict[str, Any]]) -> float | None:
    """Calendar days between the first and last reading, when datable."""
    first, last = points[0].get("date"), points[-1].get("date")
    if first and last:
        try:
            span = (date.fromisoformat(str(last)) - date.fromisoformat(str(first))).days
        except ValueError:
            span = None
        if span:
            # Callers pass date-ordered history, but the distance between two
            # dates does not depend on which end you start from, and a negative
            # divisor here would invert the rate and project the payout into
            # the past rather than the future.
            return float(abs(span))
    # No usable dates: fall back to the interval count, which is correct when
    # readings really are daily and is the best available otherwise.
    return float(len(points) - 1) or None


def project(
    current_balance: float,
    service: dict[str, Any] | None,
    history: list[dict[str, Any]] | None,
    balance_currency: str | None = None,
    *,
    after_first: bool = False,
) -> dict[str, Any]:
    """How long until this can be cashed out?

    Every branch that cannot answer says so specifically. "Not enough data yet"
    and "this is not earning" are different problems with different fixes, and
    collapsing them into one shrug helps nobody.
    """
    # The threshold has to be in the BALANCE's unit, not the provider's. For
    # Storj the collector records USD and the catalog declares the minimum in
    # STORJ, so `remaining = 4.0 - 3.50` produced "0.50 to go" where the two
    # numbers were dollars and tokens. min_payout_in returns None when they
    # cannot be reconciled, which every branch below already treats as "no
    # documented minimum" — no estimate rather than a wrong one.
    balance = float(current_balance or 0.0)
    eligible, threshold = cashout_eligibility(balance, service, balance_currency, after_first=after_first)
    # Every number below is in the balance's unit. Fiat reads as before; a coin
    # keeps its small units: ".2f" said "0.01 to go" for 0.00598576 BTC.
    from app import exchange_rates

    fiat = exchange_rates.is_fiat(balance_currency)

    def amount(value: float) -> str:
        return format_amount(value, balance_currency)

    def minimum(value: float) -> str:
        return f"{value:g}" if fiat else amount(value)

    def per_day(value: float) -> str:
        return f"{value:.4f}" if fiat else amount(value)

    if threshold is None:
        return {
            "state": NO_THRESHOLD,
            "days": None,
            "summary": t("payouts.service_does_not_publish_minimum"),
        }
    if threshold == 0:
        return {
            "state": NO_MINIMUM_REQUIRED,
            "days": 0,
            "remaining": 0.0,
            "summary": t("payouts.service_has_no_minimum_whatever"),
        }
    if eligible:
        return {
            "state": REACHED,
            "days": 0,
            "remaining": 0.0,
            "summary": t("payouts.you_have_reached_minimum_can", threshold=minimum(threshold)),
        }

    if eligible is None or balance == threshold:
        cashout = (service or {}).get("cashout") or {}
        summary = t("payouts.balance_must_exceed", threshold=minimum(threshold))
        if eligible is None:
            from app import catalog
            from app.i18n import current

            notes = cashout.get("notes")
            slug = (service or {}).get("slug")
            summary = catalog.translate(f"{slug}.cashout.notes", notes, current()) if notes else ""
        return {
            "state": NOT_ENOUGH_DATA,
            "days": None,
            "summary": summary or t("app.claim.cannot_tell"),
        }

    remaining = threshold - balance
    rate = daily_rate(history)
    if rate is None:
        return {
            "state": NOT_ENOUGH_DATA,
            "days": None,
            "remaining": round(remaining, 12),
            "summary": (t("payouts.go_there_not_enough_history", remaining=amount(remaining))),
        }
    if rate <= 0:
        return {
            "state": NOT_EARNING,
            "days": None,
            "remaining": round(remaining, 12),
            "summary": (t("payouts.go_but_has_earned_nothing", remaining=amount(remaining))),
        }

    days = remaining / rate
    if days > MAX_PROJECTION_DAYS:
        return {
            "state": TOO_FAR,
            "days": None,
            "remaining": round(remaining, 12),
            "rate_per_day": round(rate, 12),
            "summary": (t("payouts.day_would_take_over_year", rate=per_day(rate), threshold=minimum(threshold))),
        }
    return {
        "state": PROJECTED,
        "days": round(days, 1),
        "remaining": round(remaining, 12),
        "rate_per_day": round(rate, 12),
        "summary": t(
            "payouts.days_to_minimum", days=int(format(days, ".0f")), threshold=minimum(threshold), rate=per_day(rate)
        ),
    }
