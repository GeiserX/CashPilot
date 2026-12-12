"""The catalogue never states a typical or expected earnings figure.

The server UI, Desktop and Android show catalogue text as fact. "An RTX 3060
earns approximately $0.048/hr", "typical $4-8/month" and "up to ~$490/month"
were true on the day someone looked them up, then went stale as token prices,
difficulty and demand moved. The app cannot keep them true, so the catalogue
does not state them. What a user's own nodes earn is measured by the app.

Flagged, in any English text field of any services/**/*.yml entry:

* a money amount (or range) per hour, day, week, month or year, written as
  "/month", "per day", "a month", "an hour" or "in 30 days";
* "typical", "expected", "average", "estimate" or "ceiling" next to a money amount.

Not flagged, because they are terms the provider publishes, not earnings:
a per-unit rate ("$0.10/GB", "$1.35/TB stored per month"), a minimum payout,
a fee, a sign-up bonus and a hardware price.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest
import yaml

from app.catalog import SERVICES_DIR, is_service_file

# Docker setup instructions and environment field descriptions are visible in the UI.
NOT_TEXT = {"command", "entrypoint", "health_probe"}

_NUM = r"\d[\d,]*(?:\.\d+)?"
AMOUNT = (
    r"(?:"
    rf"[$€£]\s?{_NUM}(?:\s?(?:-|–|to)\s?[$€£]?{_NUM})?"
    rf"|\b(?:USD|EUR|US\$)\s?{_NUM}(?:\s?(?:-|–|to)\s?{_NUM})?"
    rf"|\b{_NUM}\s?(?:USD|EUR|USDT|USDC|dollars?|cents?|bucks)\b"
    r"|\b(?:one|a few|a couple of)\s+(?:cents?|dollars?|bucks)\b"
    r"|\b(?:single|double|triple)[- ]digit dollars?\b"
    r")"
)
_COUNT = r"(?:a|an|one|two|three|four|five|six|seven|eight|nine|ten|\d+)"
PERIOD = r"(?:hrs?|hours?|h|days?|weeks?|wks?|mo|mos|months?|years?|yrs?)\b"
PER_TIME = re.compile(
    rf"{AMOUNT}(?:\s+(?:earned|made|paid))?\s*(?:/\s*|\bper\s+|\ba\s+|\ban\s+|\b(?:in|over)\s+{_COUNT}(?:\s+to\s+{_COUNT})?\s+){PERIOD}",
    re.IGNORECASE,
)
TYPICAL = r"\b(?:typical(?:ly)?|expected|averag(?:e|ed|es|ing)|estimat(?:e|ed|es|ing)|ceilings?)\b"
# Look for an amount within the same clause as the estimate.
TYPICAL_BEFORE = re.compile(rf"{TYPICAL}(?P<gap>[^.;:()]{{0,40}}?){AMOUNT}", re.IGNORECASE)
TYPICAL_AFTER = re.compile(rf"{AMOUNT}\s+{TYPICAL}", re.IGNORECASE)
NOT_EARNINGS = re.compile(
    r"\b(?:fees?|minimum|min|payouts?|withdrawals?|threshold|hardware|stake|price[ds]?|bonus|costs?)\b", re.IGNORECASE
)
PER_UNIT = re.compile(r"(?:/|per\s+)\s*(?:[KMGT]i?B|bytes?)\b", re.IGNORECASE)
CHARGE_AFTER = re.compile(
    rf"(?:\s*(?:/|per\s+){PERIOD})?\s+(?:(?:subscription|service|network|transaction)\s+)?(?:fees?|costs?|price)\b",
    re.IGNORECASE,
)
CHARGE_BEFORE = re.compile(r"\b(?:fees?|costs?|price)\s*(?:(?:is|are|of|:)\s*)?$", re.IGNORECASE)
TERM_BEFORE = re.compile(rf"{NOT_EARNINGS.pattern}\s*(?:(?:is|are|of|:)\s*)?$", re.IGNORECASE)
DEDUCTION = re.compile(r"\b(?:after|before|minus|less|net of|excluding|including)\s+(?:\w+\s+)?$", re.IGNORECASE)


def _labels_amount(before: str, label: re.Pattern[str]) -> bool:
    """In “earnings after fees are $5”, the amount describes earnings."""
    match = label.search(before)
    return match is not None and not DEDUCTION.search(before[: match.start()])


def earnings_figures(text: str) -> list[str]:
    """Every typical or time-based earnings figure in ``text``, as quoted from it."""
    found = [
        m.group(0)
        for m in PER_TIME.finditer(text)
        if not _labels_amount(text[: m.start()], CHARGE_BEFORE) and not CHARGE_AFTER.match(text[m.end() :])
    ]
    for m in TYPICAL_BEFORE.finditer(text):
        after = text[m.end() :].lstrip()
        if (
            _labels_amount(m.group("gap"), TERM_BEFORE)
            or CHARGE_AFTER.match(text[m.end() :])
            or NOT_EARNINGS.match(after)
            or PER_UNIT.match(after)
        ):
            continue
        found.append(m.group(0))
    found += [m.group(0) for m in TYPICAL_AFTER.finditer(text) if not NOT_EARNINGS.match(text[m.end() :].lstrip())]
    return found


def _text_fields(node: object, path: str = ""):
    if isinstance(node, dict):
        for key, value in node.items():
            if str(key) not in NOT_TEXT:
                yield from _text_fields(value, f"{path}.{key}" if path else str(key))
    elif isinstance(node, list):
        for i, value in enumerate(node):
            yield from _text_fields(value, f"{path}.{i}")
    elif isinstance(node, str):
        yield path, node


def _entries() -> list[Path]:
    return sorted(p for pattern in ("*.yml", "*.yaml") for p in SERVICES_DIR.rglob(pattern) if is_service_file(p))


ENTRIES = _entries()


def test_setup_text_is_checked():
    docker = {"setup": "Setup instructions", "env": [{"description": "Field description"}]}
    assert dict(_text_fields({"docker": docker})) == {
        "docker.setup": "Setup instructions",
        "docker.env.0.description": "Field description",
    }


def test_a_later_fee_does_not_hide_earnings():
    assert earnings_figures("Earn $5/month and pay a $2/month subscription fee.") == ["$5/month"]


def test_the_catalogue_was_found():
    assert len(ENTRIES) > 50


@pytest.mark.parametrize("path", ENTRIES, ids=[p.stem for p in ENTRIES])
def test_no_typical_or_time_based_earnings_figure(path: Path):
    entry = yaml.safe_load(path.read_text(encoding="utf-8"))
    slug = entry.get("slug", path.stem)
    hits = [
        f"{slug}: {field}: {figure!r} in {text.strip()!r}"
        for field, text in _text_fields(entry)
        for figure in earnings_figures(text)
    ]
    assert not hits, (
        "Catalogue text states a typical or time-based earnings figure. It goes stale, so say what earnings "
        "depend on instead (per-unit rates, minimums, fees and hardware prices are fine):\n" + "\n".join(hits)
    )


@pytest.mark.parametrize(
    "text",
    [
        "An RTX 3060 earns approximately $0.048/hr.",
        "RTX 3060 ~$1-3/day.",
        "Earnings vary by location ($2-50/month).",
        "ROI has dropped significantly - typical $4-8/month.",
        "RTX 4090 claims of $500-1000/mo (likely lower in practice).",
        'a ceiling ("up to ~$490/month") for a single card',
        "hashrate.no estimated about $2.45 a day on Pearl",
        "1 kH/s was worth about $1 a month",
        "The site's llms.txt claims $10-30 a month per device.",
        "about $0.57 in 30 days",
        "such as one cent a day across four devices",
        "made $5 in three days and cashed out",
        "about $3 earned over three to four years",
        "nodes averaged 11.14 xBZZ per month (under $1/month at observed prices)",
        "An RTX 3090 typically earns $0.20-0.40/hr when rented.",
        "Our estimate is about $0.02 for a 60 MH/s card",
        "season 2 estimates in the single to low double-digit dollar range",
        "The $1 ceiling is a cautious placeholder",
        "Expected earnings are $5.",
        "Expected earnings after fees are $5.",
        "Expected earnings before costs are $5.",
        "Expected earnings after transaction fees are $5/month.",
        "Earn $5/month after paying a subscription fee.",
        "against a typical USD 3-6 a month",
    ],
)
def test_the_guard_flags(text: str):
    assert earnings_figures(text), text


@pytest.mark.parametrize(
    "text",
    [
        "The help centre gives $0.10 per GB shared on a desktop.",
        "The typical rate is $0.10/GB.",
        "An average of $1 per TB stored per month.",
        "There is a subscription fee of $2/month.",
        "A $2/month subscription fee applies.",
        "A $2/month fee applies.",
        "A typical $2/month subscription fee applies.",
        "The expected subscription fee is $2.",
        "The average cost is $2/month.",
        "A $5 average fee applies.",
        "Wipter claims to pay up to $1/GB.",
        "get paid $1.35/TB stored per month plus $1/TB egress",
        "Sia recommends pricing storage at $1 per TB per month",
        "The typical TRC-20 fee takes 30% of the $10 minimum withdrawal.",
        "Tipalti charges $2.02 per payment.",
        "Requires dedicated hardware ($500+).",
        "Requires 4,000 PRE stake (~$100-200).",
        "$3 sign-up bonus with this link",
        "Withdrawals are in crypto from $5.",
        "Up to 2.4 NODR a day per wallet.",
        "3 GiB a day of free UR data per friend",
        "Check your actual power costs before relying on a profit estimate.",
        "Clore publishes ceilings, not averages.",
    ],
)
def test_the_guard_keeps(text: str):
    assert not earnings_figures(text), earnings_figures(text)
