"""What interrupts the household: the bell number and the pushes, and when.

Settings > Notifications writes one JSON value under the config key
``notifications``. A missing or unreadable value means the defaults below, and
the defaults are exactly what CashPilot did before this setting existed: every
alert pushes at any hour, Money waiting reminders push from 09:00 to 21:00
only, and every bell entry counts on the badge. So an upgrade changes nothing.

The alert kinds are grouped, and the groups are data. A new alert kind is one
more name in a group's ``kinds``; a new group is one more ``Group`` line, with
its ``settings.notify.kind.*`` and ``settings.notify.ex.*`` texts. tests/test_notify_prefs.py fails when a
kind that pushes or reaches the bell belongs to no group.

These choices change only what interrupts someone. The bell list and the
Dashboard always show every problem.
"""

from __future__ import annotations

import json
import logging
import re
from collections.abc import Callable
from dataclasses import dataclass
from datetime import datetime
from typing import Any

from app.i18n import t

logger = logging.getLogger(__name__)

CONFIG_KEY = "notifications"
VERSION = 1


@dataclass(frozen=True)
class Group:
    id: str
    #: The alert kinds (the ``kind`` of an alert row and of a webhook push).
    kinds: tuple[str, ...]
    #: Which preset turns the group on: "money" (Only money) or "problems" (Only problems).
    family: str
    #: False: the group never shows in the bell (Money waiting reminders show on
    #: the Dashboard), so it has no Bell number choice.
    bell: bool = True
    #: Its name and an example in Settings, in the reader's language.
    label: Callable[[], str] = lambda: ""
    example: Callable[[], str] = lambda: ""


GROUPS: tuple[Group, ...] = (
    Group(
        "reminders",
        # "claim": the daily rewards auto-claim claimed one, or stopped and needs you.
        ("obligation", "reminder", "claim"),
        "money",
        bell=True,
        label=lambda: t("settings.notify.kind.reminders"),
        example=lambda: t("settings.notify.ex.reminders"),
    ),
    Group(
        "payouts",
        ("payout",),
        "money",
        label=lambda: t("settings.notify.kind.payouts"),
        example=lambda: t("settings.notify.ex.payouts"),
    ),
    Group(
        "collection",
        # "retention": deleting old earnings would change a report, so retention stopped.
        ("collector", "notice", "account_disabled", "retention"),
        "problems",
        label=lambda: t("settings.notify.kind.collection"),
        example=lambda: t("settings.notify.ex.collection"),
    ),
    Group(
        "slowed",
        ("flatline", "stall"),
        "problems",
        label=lambda: t("settings.notify.kind.slowed"),
        example=lambda: t("settings.notify.ex.slowed"),
    ),
    Group(
        "fleet",
        ("container", "missing", "proxied", "proxy_cap", "docker", "worker", "image_update"),
        "problems",
        label=lambda: t("settings.notify.kind.fleet"),
        example=lambda: t("settings.notify.ex.fleet"),
    ),
    Group(
        "activity",
        ("activity_mail", "activity_lan", "activity_spike"),
        "problems",
        label=lambda: t("settings.notify.kind.activity"),
        example=lambda: t("settings.notify.ex.activity"),
    ),
)
_BY_KIND = {kind: g for g in GROUPS for kind in g.kinds}

#: Problems that still push in quiet hours set to "Urgent problems only": an
#: earner or a box that stopped, and an account that was locked out. A collector
#: failure is urgent only when the provider refused the login (the caller says so).
#: Kinds whose job sends them again, so quiet hours make them wait rather than
#: drop them: a Money waiting reminder reached at night goes out at the first
#: hourly run after quiet hours end, and an auto-claim push ("claim", kept in
#: claim_state.notify_pending) at the first auto-claim run after that.
WAITS = frozenset({"obligation", "reminder", "claim"})

URGENT_KINDS = frozenset({"account_disabled", "container", "missing", "worker", "docker", "proxied"})

#: What still pushes in quiet hours. "alerts": every alert, only reminders wait
#: (the behaviour before this setting). "urgent": urgent problems only. "none": nothing.
LET_THROUGH = ("alerts", "urgent", "none")

_TIME = re.compile(r"^([01]\d|2[0-3]):([0-5]\d)$")


def defaults() -> dict[str, Any]:
    kinds: dict[str, dict[str, bool]] = {}
    for g in GROUPS:
        kinds[g.id] = {"push": True, "badge": True} if g.bell else {"push": True}
    return {
        "version": VERSION,
        "kinds": kinds,
        "quiet": {"on": True, "from": "21:00", "to": "09:00", "days": list(range(7)), "let_through": "alerts"},
    }


def normalize(raw: Any) -> dict[str, Any]:
    """A complete, valid settings dict from what was stored or sent.

    Raises ValueError on a value that is present and wrong, so a save can say
    what is wrong. A group the value does not name keeps its default, so a
    group added later starts as it always behaved.
    """
    if not isinstance(raw, dict):
        raise ValueError("settings must be an object")
    out = defaults()
    kinds = raw.get("kinds", {})
    if not isinstance(kinds, dict):
        raise ValueError("kinds must be an object")
    for g in GROUPS:
        choice = kinds.get(g.id)
        if choice is None:
            continue
        if not isinstance(choice, dict):
            raise ValueError(f"kinds.{g.id} must be an object")
        for field in out["kinds"][g.id]:
            if field in choice:
                if not isinstance(choice[field], bool):
                    raise ValueError(f"kinds.{g.id}.{field} must be true or false")
                out["kinds"][g.id][field] = choice[field]
    quiet = raw.get("quiet", {})
    if not isinstance(quiet, dict):
        raise ValueError("quiet must be an object")
    q = out["quiet"]
    if "on" in quiet:
        if not isinstance(quiet["on"], bool):
            raise ValueError("quiet.on must be true or false")
        q["on"] = quiet["on"]
    for field in ("from", "to"):
        if field in quiet:
            if not isinstance(quiet[field], str) or not _TIME.match(quiet[field]):
                raise ValueError(f"quiet.{field} must be HH:MM")
            q[field] = quiet[field]
    if q["from"] == q["to"]:
        raise ValueError("quiet hours must start and end at different times")
    if "days" in quiet:
        days = quiet["days"]
        if not isinstance(days, list) or not all(isinstance(d, int) and not isinstance(d, bool) for d in days):
            raise ValueError("quiet.days must be a list of weekday numbers")
        if any(d < 0 or d > 6 for d in days):
            raise ValueError("quiet.days must be 0 (Monday) to 6 (Sunday)")
        q["days"] = sorted(set(days))
    if "let_through" in quiet:
        if quiet["let_through"] not in LET_THROUGH:
            raise ValueError(f"quiet.let_through must be one of {', '.join(LET_THROUGH)}")
        q["let_through"] = quiet["let_through"]
    return out


_current: dict[str, Any] = defaults()


def current() -> dict[str, Any]:
    return _current


def set_current(settings: dict[str, Any]) -> None:
    global _current
    _current = settings


def load(stored: str | None) -> dict[str, Any]:
    """Make the stored value current. A missing or broken one means the defaults."""
    settings = defaults()
    if stored:
        try:
            settings = normalize(json.loads(stored))
        except (ValueError, TypeError) as exc:
            # A broken value must not stop the pushes: the defaults are today's behaviour.
            logger.warning("Notification settings unreadable, using the defaults: %s", exc)
    set_current(settings)
    return settings


def group_of(kind: str) -> Group | None:
    return _BY_KIND.get(kind)


def _minutes(hhmm: str) -> int:
    h, m = hhmm.split(":")
    return int(h) * 60 + int(m)


def in_quiet_hours(now: datetime, settings: dict[str, Any] | None = None) -> bool:
    """Whether ``now`` (local time) is inside quiet hours.

    A day means the quiet time that starts on it: with 21:00 to 09:00 and only
    Friday ticked, Friday 22:00 and Saturday 08:00 are quiet, Saturday 22:00 is not.
    """
    q = (settings or _current)["quiet"]
    if not q["on"]:
        return False
    start, end = _minutes(q["from"]), _minutes(q["to"])
    minute = now.hour * 60 + now.minute
    day = now.weekday()
    if start < end:
        return day in q["days"] and start <= minute < end
    # Overnight: the evening part belongs to today, the morning part to yesterday.
    if minute >= start:
        return day in q["days"]
    if minute < end:
        return (day - 1) % 7 in q["days"]
    return False


def needs_clock(kind: str, settings: dict[str, Any] | None = None) -> bool:
    """Whether quiet hours can stop this kind, so the caller must look up local time."""
    s = settings or _current
    if not s["quiet"]["on"]:
        return False
    return kind in WAITS or s["quiet"]["let_through"] != "alerts"


def should_push(
    kind: str, now: datetime | None = None, *, urgent: bool = False, settings: dict[str, Any] | None = None
) -> bool:
    """Whether a push of this kind goes out now.

    ``now`` is local time, needed only when needs_clock() says so. A kind in no
    group pushes as it always did, except in quiet hours set to stop alerts.
    """
    s = settings or _current
    g = group_of(kind)
    if g is not None and not s["kinds"][g.id]["push"]:
        return False
    if now is None or not in_quiet_hours(now, s):
        return True
    if kind in WAITS:
        return False
    let = s["quiet"]["let_through"]
    return let == "alerts" or (let == "urgent" and urgent)


def badge_off_kinds(settings: dict[str, Any] | None = None) -> list[str]:
    """The alert kinds the bell number does not count."""
    s = settings or _current
    return sorted(k for g in GROUPS if g.bell and not s["kinds"][g.id]["badge"] for k in g.kinds)
