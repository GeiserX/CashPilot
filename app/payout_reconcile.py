"""Reconcile recorded earnings against payout RECEIPTS, never against a balance.

CashPilot-l09j. This module exists mainly to make one specific wrong feature
hard to build, so the reasoning is here rather than in a commit message.

THE TEMPTING VERSION: compare recorded earnings against the on-chain balance
and flag a shortfall as "this service is reporting money it is not sending".
**That inference does not hold.** A low or zero balance is equally consistent
with the user having withdrawn or moved the funds, which is the normal thing to
do with money. Shipping it would produce confident accusations against services
that paid correctly.

So this module never looks at a balance at all. The only question it can answer
is "did anything ever ARRIVE at this address, and when", and the only claim it
will make is the one receipts actually support.

The distinction the whole module turns on:

    receipts is None  -> we could not look. Says NOTHING about the service.
    receipts == []    -> we looked, and nothing has ever arrived.

Those are different claims and only the second can support a finding. This is
the same three-valued rule the rest of the codebase runs on -- absent is not
zero, and it is not true either -- applied to receipts rather than to money.

Receipts come from ``app/payout_receipts.py``. Bitcoin is read without a key;
Ethereum and Polygon need an Etherscan key the user supplies themselves,
because keyless public JSON-RPC cannot list transfers. Without one,
``receipts`` is None and this reports NO_KEY, an honest "not checked".

Silence at an address means something only when a payout was DUE, and that
needs ``PayoutTerms``: the service pays by itself, the payee's own threshold is
known in the unit of the recorded balance, and that balance stayed above it
for MIN_SPAN_DAYS. Without terms there is no finding.

Terms come only from ``app/payout_findings.py``, and only where each input is
sound (CashPilot-ftrt). An adversarial review found four ways the recorded
inputs could accuse a service that paid, and each has its answer there:

* a pool's catalog minimum is often only the lowest threshold a user may pick:
  terms need ``cashout.min_fixed``, a minimum nobody can change;
* a recorded series was not bound to the address it is compared against: only
  readings stored with that very address count (``earnings.payout_address``);
* the daily upsert kept one reading a day and lost a dip below the minimum:
  the minimum and continuity checks use each day's low (``earnings.daily_low``),
  growth uses the newest day's last balance, and a missing day ends the run;
* one account can sum several nodes against a per-node minimum: a provider
  read node by node is never a single payee.
"""

from __future__ import annotations

from dataclasses import dataclass
from decimal import Decimal
from typing import Any

# --- verdicts -------------------------------------------------------------
# Only ONE of these is a finding about the service. The rest describe the state
# of our own knowledge, and must never be rendered as if they described theirs.

NO_KEY = "no_key"
"""No explorer key, so no receipts could be fetched. Not a finding."""

NOT_APPLICABLE = "not_applicable"
"""No payout address is known for this service. Not a finding."""

INSUFFICIENT_HISTORY = "insufficient_history"
"""Too few earnings observations to say anything. Not a finding."""

NO_EARNINGS_CLAIMED = "no_earnings_claimed"
"""The balance stayed above the minimum but did not grow while it did, so
nothing new was earned there: the service may not have had a chance to pay (a
pool pays when it finds a block, and the balance grows when it does). Not a
finding."""

RECEIPTS_SEEN = "receipts_seen"
"""Money has arrived at the address. The service is paying."""

NOT_CHECKED = "not_checked"
"""Receipts could not be read for another reason: the explorer failed, or no
explorer can answer for this chain. Not a finding."""

TERMS_UNKNOWN = "terms_unknown"
"""We cannot tell whether a payout was due: the catalog states no minimum, the
minimum is in another unit than the recorded balance, or the balance is the sum
of several payees. Not a finding."""

PAID_ON_REQUEST = "paid_on_request"
"""The service pays only when the user asks, so an address that has received
nothing says nothing about the service. Not a finding."""

BELOW_MINIMUM = "below_minimum"
"""The recorded balance has not stayed above the payout minimum for long
enough, so no payout is due yet. Not a finding."""

NOTHING_EVER_ARRIVED = "nothing_ever_arrived"
"""THE ONLY FINDING. Earnings rose over a sustained window and the address has
received nothing, ever. Never emitted from a balance, and never from a
shortfall."""

#: Minimum number of earnings observations before any verdict beyond
#: INSUFFICIENT_HISTORY. A single snapshot cannot support a claim about time.
MIN_OBSERVATIONS = 3

#: Minimum span, in days, over which earnings must have risen before silence at
#: the address means anything. A service that started earning yesterday has not
#: had a chance to pay.
MIN_SPAN_DAYS = 7


@dataclass(frozen=True)
class Observation:
    """One recorded earnings reading: a balance at a point in time, in ``currency``."""

    day: str
    amount: Decimal
    currency: str | None = None
    closing_amount: Decimal | None = None


@dataclass(frozen=True)
class PayoutTerms:
    """What the catalog says about when a service pays.

    ``automatic`` is ``cashout.method == "auto"``. ``minimum`` is
    ``cashout.min_amount`` in ``currency``; None means the catalog does not say.
    ``single_payee`` is False when the recorded balance adds up several payees
    (one per node), so no single payee is shown to have reached the minimum.
    """

    automatic: bool
    minimum: Decimal | None
    currency: str | None
    single_payee: bool = True


def _span_days(observations: list[Observation]) -> int:
    """Calendar span between the first and last observation, in whole days."""
    if len(observations) < 2:
        return 0
    ordered = sorted(observations, key=lambda o: o.day)
    from datetime import date

    try:
        first = date.fromisoformat(ordered[0].day)
        last = date.fromisoformat(ordered[-1].day)
    except ValueError:
        # An unparseable day is a reason to say nothing, never a reason to
        # assume the window is wide enough.
        return 0
    return (last - first).days


def _held_above(observations: list[Observation], minimum: Decimal, currency: str) -> list[Observation]:
    """The latest unbroken run of daily observations strictly above ``minimum``.

    Strictly: a pool pays once the balance passes its threshold, so a balance
    sitting exactly on it may not be due.

    A reading below the minimum ends the run: the balance dropped (a payout to
    some other address, or a reset), or it never got there. Either way the time
    before it says nothing about whether a payout is overdue now. A missing day
    ends it too: nobody saw the balance that day, so it may have dropped. So
    does a reading in another unit than ``currency``: it cannot be compared.

    A drop ends it as well, even above the minimum: the balance only grows
    until something is paid out, so a drop means money left.

    Everything before the run is ignored, so an older reading, however high or
    in whatever unit, cannot hide or make a run.
    """
    from datetime import date

    run: list[Observation] = []
    for o in sorted(observations, key=lambda o: o.day):
        if (o.currency or "").upper() != currency.upper() or o.amount <= minimum:
            run = []
            continue
        if run:
            try:
                gap = (date.fromisoformat(o.day) - date.fromisoformat(run[-1].day)).days
            except ValueError:
                gap = None
            if gap != 1 or o.amount < run[-1].amount:
                run = []
        run = [*run, o]
    return run


def reconcile(
    *,
    address: str | None,
    observations: list[Observation] | None,
    receipts: list[dict[str, Any]] | None,
    terms: PayoutTerms | None = None,
    unchecked: str | None = None,
) -> dict[str, Any]:
    """Return a verdict about whether a service has ever actually paid.

    `receipts` is the load-bearing argument and its three states are distinct:

    * ``None``  -- not checked (no key, lookup failed, chain unsupported).
    * ``[]``    -- checked, and nothing has ever arrived.
    * non-empty -- money has arrived.

    ``unchecked`` says why ``receipts`` is None: ``"no_key"`` (the default)
    or any other reason, which reports NOT_CHECKED. ``terms`` is what the
    catalog says about when the service pays; without it there is no finding.

    A balance is deliberately not a parameter. There is no way to pass one in,
    which is the point: the wrong inference cannot be expressed through this
    interface.
    """
    if not address:
        return _verdict(NOT_APPLICABLE, "No payout address is known for this service.")

    # Not checked. This must never collapse into "nothing arrived" -- that is
    # the single most damaging confusion available here, because it turns our
    # own missing key into an accusation against the service.
    if receipts is None:
        if unchecked not in (None, "no_key"):
            return _verdict(NOT_CHECKED, f"Not checked: {unchecked}.")
        return _verdict(
            NO_KEY,
            "Not checked. Reading incoming transfers needs an explorer API key, "
            "which you supply yourself; free public endpoints cannot answer it.",
        )

    if receipts:
        # Says only that something arrived, not who sent it: the address may
        # also receive money from elsewhere.
        return _verdict(RECEIPTS_SEEN, "Incoming transfers have reached this address.")

    # From here on, receipts is a CONFIRMED empty list.
    if terms is None:
        return _verdict(TERMS_UNKNOWN, "The catalog does not say when this service pays.")
    if not terms.automatic:
        return _verdict(
            PAID_ON_REQUEST,
            "This service pays only when you ask, so an address that has received nothing says nothing about it.",
        )

    obs = observations or []
    if len(obs) < MIN_OBSERVATIONS:
        return _verdict(
            INSUFFICIENT_HISTORY,
            f"Only {len(obs)} earnings observation(s); at least {MIN_OBSERVATIONS} "
            "are needed before silence at the address means anything.",
        )

    span = _span_days(obs)
    if span < MIN_SPAN_DAYS:
        return _verdict(
            INSUFFICIENT_HISTORY,
            f"Readings cover only {span} day(s); a service needs longer "
            f"than {MIN_SPAN_DAYS} days before silence is meaningful.",
        )

    # Whether a payout was ever due. Comparing a balance in MYST against a
    # minimum in USD, or a sum of several nodes against a per-node minimum,
    # would manufacture a debt nobody owes. Only the newest reading's unit
    # decides here: an older reading in another unit only ends the run.
    newest = max(obs, key=lambda o: o.day)
    if (
        terms.minimum is None
        or not terms.single_payee
        or not terms.currency
        or (newest.currency or "").upper() != terms.currency.upper()
    ):
        return _verdict(TERMS_UNKNOWN, "We cannot tell whether the balance reached the payout minimum.")

    held = _held_above(obs, terms.minimum, terms.currency)
    held_days = _span_days(held)
    if held_days < MIN_SPAN_DAYS:
        return _verdict(
            BELOW_MINIMUM,
            f"The balance has not stayed above the payout minimum ({terms.minimum} {terms.currency}) "
            f"for at least {MIN_SPAN_DAYS} days, so no payout is due yet.",
        )

    # It must have GROWN while already above the minimum. A pool credits you
    # when it finds a block and pays in that same block, so growth inside the
    # run means a block passed while a payout was due. A flat run may be a
    # stretch with no block, when the pool had no chance to pay.
    closing_amount = held[-1].closing_amount
    if closing_amount is None:
        closing_amount = held[-1].amount
    if closing_amount <= held[0].amount:
        return _verdict(
            NO_EARNINGS_CLAIMED,
            "The balance stayed above the payout minimum but did not grow, so the service may not "
            "have had a chance to pay yet.",
        )

    return _verdict(
        NOTHING_EVER_ARRIVED,
        f"The balance stayed above the payout minimum for {held_days} days, "
        "but nothing has ever arrived at this payout address.",
        held_days=held_days,
    )


def _verdict(state: str, detail: str, **extra: Any) -> dict[str, Any]:
    """Shape every result identically, and mark which one is a finding.

    `is_finding` is computed here rather than by each caller so that a new
    verdict added later defaults to NOT being an accusation.
    """
    return {
        "state": state,
        "detail": detail,
        "is_finding": state == NOTHING_EVER_ARRIVED,
        **extra,
    }
