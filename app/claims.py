"""Daily rewards: the Claim button and the opt-in auto-claim (docs/daily-rewards.md).

Some providers pay a recurring reward only when the user acts: a daily pot, a
check-in, a boost every few hours, a monthly pool claim. The catalog says which
ones (``daily_reward:`` in a service YAML, checked by
``catalog.validate_daily_reward``), and this module works out, per service,
whether a claim is due now and what CashPilotClub may do about it.

Pure, like ``obligations.py``: no I/O, no clock, no randomness of its own. The
caller reads the stored state and the claim log, passes "now" (and a random
source for the jitter) in, and stores what comes back.

Two rules hold everywhere:

* CashPilotClub claims for the user ("call") only where the provider's terms
  were read and do not forbid it (``auto_claim.verdict: allowed``), where a
  claim adapter exists (app/claim_adapters.py), and where the user saved the
  login it needs. Everywhere else the Claim button opens the provider's own
  page, so nothing reaches the account by a method the provider did not set up.
* Only a claim, or the user saying "Not today", closes a window. Opening the
  provider's page does not: the tab may have failed, or the user may not have
  finished.
"""

from __future__ import annotations

import math
import random
import re
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any

#: Log results that close the current window.
SATISFIED = frozenset({"claimed", "skipped"})
#: Every result a claim_log row may carry.
RESULTS = frozenset(
    {"claimed", "opened", "skipped", "not_due", "captcha", "rate_limited", "auth", "error", "turned_off"}
)
TRIGGERS = frozenset({"manual", "auto", "user", "system"})
#: Why auto-claim is paused until the owner presses Resume.
PAUSES = frozenset({"captcha", "auth", "failures"})

#: Claim requests allowed in one window before auto-claim stops and asks for the user.
MAX_POSTS_PER_WINDOW = 3
#: A status read the job trusts before it reads again.
STATUS_TTL = timedelta(hours=6)
#: A log time this far in the future is a clock that jumped back: ignored.
CLOCK_SKEW = timedelta(minutes=5)
#: Backoff after a failed attempt: BACKOFF_BASE * 2**failures, at most BACKOFF_MAX.
BACKOFF_BASE = timedelta(minutes=30)
BACKOFF_MAX = timedelta(hours=24)
#: The doubling stops here: BACKOFF_BASE * 2**6 is already past BACKOFF_MAX,
#: and a larger power overflows timedelta after a long outage.
_BACKOFF_STEPS = 6
#: The longest provider wait (Retry-After) honoured. Our own backoff stops at
#: BACKOFF_MAX, but a provider that asks for two days gets two days; only a
#: wait past this is cut, so a broken header cannot hold off a monthly pool forever.
RETRY_AFTER_MAX = timedelta(days=31)

# The jitter windows. Never at the second a window opens: a fleet of installs
# claiming on the hour is exactly the pattern a provider's abuse check looks for.
JITTER_AFTER_WINDOW = (timedelta(minutes=15), timedelta(hours=6))
JITTER_RECHECK = (timedelta(0), timedelta(minutes=60))
JITTER_BACKOFF = (timedelta(0), timedelta(minutes=10))

_HEX_ID = re.compile(r"0x[0-9a-fA-F]{40,}")
_EMAIL = re.compile(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)+")


def reward_of(service: dict[str, Any]) -> dict[str, Any] | None:
    """The service's validated ``daily_reward`` block when a reward exists, else None."""
    reward = service.get("daily_reward")
    return reward if isinstance(reward, dict) and reward.get("exists") is True else None


def verdict_of(reward: dict[str, Any]) -> str:
    return str((reward.get("auto_claim") or {}).get("verdict") or "unknown")


def scrub(detail: Any, limit: int = 200) -> str:
    """Log text with no on-chain id and no email in it.

    Adapters only write short codes of their own ("HTTP 503"); this is the
    second line of defence, because every reader of the household sees the log.
    """
    text = _HEX_ID.sub("0x…", str(detail or ""))
    text = _EMAIL.sub("…@…", text)
    return text.strip()[:limit]


def _utc(value: datetime) -> datetime:
    return value.replace(tzinfo=UTC) if value.tzinfo is None else value.astimezone(UTC)


def parse_time(value: Any) -> datetime | None:
    if isinstance(value, datetime):
        return _utc(value)
    try:
        return _utc(datetime.fromisoformat(str(value)))
    except (TypeError, ValueError):
        return None


def _iso(at: datetime | None) -> str | None:
    return at.isoformat() if at else None


def window_start(reward: dict[str, Any], now: datetime) -> datetime | None:
    """Where the current fixed window opened (UTC), or None for a rolling one.

    Providers rarely state the zone of "a day", so day and month windows run on
    UTC. A rolling window has no fixed start: it opens ``hours`` after the last
    claim.
    """
    now = _utc(now)
    if reward.get("window") == "day":
        return now.replace(hour=0, minute=0, second=0, microsecond=0)
    if reward.get("window") == "month":
        return now.replace(day=1, hour=0, minute=0, second=0, microsecond=0)
    return None


def next_window_at(reward: dict[str, Any], now: datetime, last_satisfied: datetime | None) -> datetime | None:
    """When the next window opens, after the current one was claimed or skipped."""
    now = _utc(now)
    start = window_start(reward, now)
    if reward.get("window") == "day":
        return start + timedelta(days=1)
    if reward.get("window") == "month":
        return (start + timedelta(days=32)).replace(day=1)
    if last_satisfied is None:
        return None
    return _utc(last_satisfied) + timedelta(hours=int(reward.get("hours") or 24))


def trusted(at: datetime | None, now: datetime) -> datetime | None:
    """``at``, unless it lies in the future: a clock that jumped back must not
    lock a window until real time catches up."""
    if at is None:
        return None
    return None if _utc(at) > _utc(now) + CLOCK_SKEW else _utc(at)


def satisfied(reward: dict[str, Any], now: datetime, last_satisfied: datetime | None) -> bool:
    """Whether the current window was already claimed or skipped."""
    last = trusted(last_satisfied, now)
    if last is None:
        return False
    start = window_start(reward, now)
    if start is not None:
        return last >= start
    return _utc(now) < last + timedelta(hours=int(reward.get("hours") or 24))


def auto_offer(reward: dict[str, Any], has_adapter: bool, has_credentials: bool) -> tuple[bool, str]:
    """Whether auto-claim may be switched on, and the reason code when not.

    The order is the order a user can do something about: the terms first
    (nothing to do), then CashPilotClub's support, then the saved login.
    """
    verdict = verdict_of(reward)
    if verdict != "allowed":
        return False, verdict  # "forbidden" | "unknown"
    if not has_adapter:
        return False, "no_adapter"
    if not has_credentials:
        return False, "no_credentials"
    return True, ""


def manual_mode(reward: dict[str, Any], has_adapter: bool, has_credentials: bool) -> str:
    """ "call": CashPilotClub claims for the user; "open": the button opens the provider's page."""
    offered, _ = auto_offer(reward, has_adapter, has_credentials)
    return "call" if offered else "open"


@dataclass
class Item:
    slug: str
    name: str
    what: str
    how: str
    window: str
    hours: int | None
    claim: str
    url: str
    manual: str
    #: True: claim now. False: claimed or skipped this window, or the provider
    #: says nothing waits. None: cannot tell.
    due: bool | None
    state: str  # "due" | "done" | "waiting" | "needs_you" | "unknown"
    next_window_at: datetime | None = None
    amount: float | None = None
    currency: str | None = None
    last: dict[str, Any] | None = None
    opened_at: datetime | None = None
    auto: dict[str, Any] = field(default_factory=dict)

    def as_dict(self) -> dict[str, Any]:
        out = dict(self.__dict__)
        for key in ("next_window_at", "opened_at"):
            out[key] = out[key].isoformat() if out[key] else None
        return out


def evaluate(
    service: dict[str, Any],
    *,
    now: datetime,
    state: dict[str, Any] | None,
    last_satisfied: datetime | None,
    last_entry: dict[str, Any] | None,
    last_opened: datetime | None,
    has_adapter: bool,
    has_credentials: bool,
) -> Item | None:
    """One service's row, or None when the catalog lists no reward for it."""
    reward = reward_of(service)
    if reward is None:
        return None
    state = state or {}
    now = _utc(now)
    offered, reason = auto_offer(reward, has_adapter, has_credentials)
    manual = "call" if offered else "open"
    done = satisfied(reward, now, last_satisfied)
    due: bool | None = not done
    amount = currency = None
    if not done and manual == "call":
        # The provider's own status, when it is fresh, beats the calendar: a
        # monthly pool may not be distributed yet on the 1st.
        status_at = trusted(parse_time(state.get("status_at")), now)
        if status_at is not None and now - status_at <= STATUS_TTL and state.get("status_due") is not None:
            due = bool(state["status_due"])
            if due:
                amount, currency = state.get("status_amount"), state.get("status_currency")
        else:
            due = None
    paused = state.get("paused") if state.get("auto_enabled") else None
    if paused:
        item_state = "needs_you"
    elif due is None:
        item_state = "unknown"
    elif due:
        item_state = "due"
    else:
        item_state = "done" if done else "waiting"
    terms = reward.get("auto_claim") or {}
    opened = trusted(last_opened, now)
    if opened is not None and not done:
        start = window_start(reward, now)
        answered = trusted(last_satisfied, now)
        # A page opened in an earlier window, or already answered with "I claimed
        # it" or "Not today", asks nothing now. Rolling windows have no start.
        if (start is not None and opened < start) or (answered is not None and opened <= answered):
            opened = None
    return Item(
        slug=service["slug"],
        name=str(service.get("name") or service["slug"]),
        what=str(reward.get("what") or ""),
        how=str(reward.get("how") or ""),
        window=str(reward["window"]),
        hours=reward.get("hours"),
        claim=str(reward["claim"]),
        url=str(reward.get("url") or ""),
        manual=manual,
        due=due,
        state=item_state,
        next_window_at=next_window_at(reward, now, trusted(last_satisfied, now)) if done else None,
        amount=amount,
        currency=currency,
        last=last_entry,
        opened_at=None if done else opened,
        auto={
            "offered": offered,
            "reason": reason,
            "enabled": bool(state.get("auto_enabled")) and offered,
            "paused": paused,
            "verdict": verdict_of(reward),
            "clause": terms.get("clause"),
            "source": terms.get("source"),
            "checked": terms.get("checked"),
            # The later of the job's own next try and a hold a failed call set,
            # so the page never promises a try the job will skip.
            "next_attempt_at": _iso(next_try(reward, state, now)) if offered and state.get("auto_enabled") else None,
        },
    )


def _jitter(rng: random.Random, bounds: tuple[timedelta, timedelta]) -> timedelta:
    low, high = bounds
    return low + timedelta(seconds=rng.uniform(0, (high - low).total_seconds()))


def provider_wait(retry_after: float | None) -> timedelta:
    """The provider's Retry-After as a duration: zero when absent or not a finite positive number."""
    try:
        seconds = float(retry_after or 0)
    except (TypeError, ValueError, OverflowError):
        return timedelta(0)
    if not math.isfinite(seconds) or seconds <= 0:
        return timedelta(0)
    return timedelta(seconds=min(seconds, RETRY_AFTER_MAX.total_seconds()))


def backoff(failures: int, retry_after: float | None = None) -> timedelta:
    """How long to wait after the ``failures``-th failure in a row (1 is the first).

    Our own doubling stops at BACKOFF_MAX; a longer wait the provider asked
    for (up to RETRY_AFTER_MAX) still holds.
    """
    wait = min(BACKOFF_BASE * (2 ** min(max(failures - 1, 0), _BACKOFF_STEPS)), BACKOFF_MAX)
    return max(wait, provider_wait(retry_after))


def next_attempt(
    reward: dict[str, Any],
    result: str,
    *,
    now: datetime,
    rng: random.Random,
    failures: int = 0,
    retry_after: float | None = None,
) -> datetime | None:
    """When the auto-claim job may try again after ``result``; None = not until Resume."""
    now = _utc(now)
    if result in ("claimed", "skipped"):
        opens = next_window_at(reward, now, now)
        return opens + _jitter(rng, JITTER_AFTER_WINDOW)
    if result == "not_due":
        return now + STATUS_TTL + _jitter(rng, JITTER_RECHECK)
    if result in ("rate_limited", "error"):
        return now + backoff(failures, retry_after) + _jitter(rng, JITTER_BACKOFF)
    # captcha, auth, failures: a person has to look first.
    return None


def latest_attempt(reward: dict[str, Any], now: datetime) -> datetime:
    """The latest time ``next_attempt`` can name when called at ``now``.

    A stored time later than this was written under a clock that ran ahead.
    """
    now = _utc(now)
    after_claim = next_window_at(reward, now, now) or now
    return max(
        after_claim + JITTER_AFTER_WINDOW[1],
        now + STATUS_TTL + JITTER_RECHECK[1],
        now + RETRY_AFTER_MAX + JITTER_BACKOFF[1],
    )


def hold_until(state: dict[str, Any], now: datetime) -> datetime | None:
    """When a failed call stops holding off the next one; None when no hold applies.

    A hold is at most ``RETRY_AFTER_MAX`` long, so one further out than that was
    written under a clock that ran ahead, and is ignored as ``trusted`` ignores
    a log time from the future.
    """
    now = _utc(now)
    until = parse_time(state.get("hold_until"))
    if until is None or until <= now or until > now + RETRY_AFTER_MAX + CLOCK_SKEW:
        return None
    return until


def next_try(reward: dict[str, Any], state: dict[str, Any], now: datetime) -> datetime | None:
    """When the auto-claim job may act next: the later of ``next_attempt_at`` and a hold.

    None means now. A ``next_attempt_at`` later than ``next_attempt`` could ever
    name from now was written under a clock that ran ahead: it counts as now,
    or auto-claim would sit idle until that date.
    """
    now = _utc(now)
    at = parse_time(state.get("next_attempt_at"))
    if at is not None and at > latest_attempt(reward, now) + CLOCK_SKEW:
        at = None
    times = [t for t in (at, hold_until(state, now)) if t is not None and t > now]
    return max(times) if times else None


def window_key(reward: dict[str, Any], now: datetime, last_satisfied: datetime | None) -> str:
    """A label for the current window, to count claim requests in it.

    A fixed window is its start. A rolling one has none of its own, so it is
    keyed by the claim that opened it (or "first" before any claim).
    """
    start = window_start(reward, now)
    if start is not None:
        return start.isoformat()
    last = trusted(last_satisfied, now)
    return last.isoformat() if last else "first"
