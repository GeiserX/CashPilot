"""Income rows and the CSV download format."""

from __future__ import annotations

import calendar
import csv
import math
import re
from bisect import bisect_right
from collections.abc import AsyncGenerator, AsyncIterator, Awaitable, Callable, Iterator
from contextlib import aclosing
from dataclasses import dataclass, field
from datetime import UTC, date, datetime, timedelta
from io import StringIO

from app import catalog, database

HEADER = (
    "date",
    "period_start",
    "kind",
    "service",
    "coin",
    "amount",
    "usd_rate",
    "usd_value",
    "local_currency",
    "local_rate",
    "local_value",
    "method",
)
# Koinly's Universal template: the five required columns, then the optional
# ones in the order of the classic 12-column file. Koinly matches columns by
# name. Koinly renamed "Label" to "Tag" in 2026.
# https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data
KOINLY_HEADER = (
    "Date",
    "Sent Amount",
    "Sent Currency",
    "Received Amount",
    "Received Currency",
    "Fee Amount",
    "Fee Currency",
    "Net Worth Amount",
    "Net Worth Currency",
    "Tag",
    "Description",
    "TxHash",
)
# The CashPilot CSV, then Koinly files for one accounting basis each. A Koinly
# file never mixes payouts with earnings, so one import cannot count the same
# money twice.
FORMATS = ("cashpilot", "koinly-cash", "koinly-accrual")
# Koinly income tags per catalog category. Mining pays for hashes, DePIN
# networks pay token rewards, and the rest pays for bandwidth, storage or
# compute that the user sells.
_KOINLY_TAGS = {"mining": "mining", "depin": "reward"}
_KOINLY_DEFAULT_TAG = "other income"
_TIMESTAMP = re.compile(r"\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}")
_CHUNK_ROWS = 500

#: The yearly reminder to download the export (docs/income-export.md) runs
#: from 1 December to 31 January. Most countries, Spain among them, tax the
#: calendar year. December says the year is about to close. January is when
#: the year is complete, and the last month it is whole here: CashPilot deletes
#: readings after database.RETENTION_DAYS days, so the first days of a year
#: start to go in early February. Filing comes later (April to June in Spain),
#: too late to export the whole year.
TAX_REMINDER_KEY = "tax_export_reminder_done"


def tax_reminder(today: date, done_on: date | None) -> tuple[int, str] | None:
    """``(tax year, phase)`` when the reminder shows today, else None.

    The phase is ``closing`` in December and ``closed`` in January. Dismissing
    it in December hides it until 1 January, when the year is complete and it
    shows once more; dismissing it in January hides it until next December.
    """
    if today.month == 12:
        year, phase, opened = today.year, "closing", date(today.year, 12, 1)
    elif today.month == 1:
        year, phase, opened = today.year - 1, "closed", date(today.year, 1, 1)
    else:
        return None
    if done_on is not None and done_on >= opened:
        return None
    return year, phase


@dataclass(frozen=True)
class Record:
    """One earned, accrued or payout amount, before it is written as a row."""

    day: str
    period_start: str
    kind: str
    service: str
    coin: str
    amount: float
    usd_rate: float | None
    local_currency: str
    local_rate: float | None
    method: str = ""
    # The payout's recorded UTC time. Earnings readings only have a day.
    at: str = ""

    @property
    def usd_value(self) -> float | None:
        return self.amount * self.usd_rate if self.usd_rate is not None else None

    @property
    def local_value(self) -> float | None:
        usd = self.usd_value
        return usd * self.local_rate if usd is not None and self.local_rate is not None else None


def csv_safe(text: str) -> str:
    # Some spreadsheet importers trim whitespace or accept full-width operators.
    if text.startswith(("\t", "\r", "\n")) or text.lstrip().startswith(("=", "+", "-", "@", "＝", "＋", "－", "＠")):
        return "'" + text
    return text


def fmt(value: float | None, places: int) -> str:
    if value is None or not math.isfinite(value):
        return ""
    return f"{value:.{places}f}".rstrip("0").rstrip(".")


def rate_on(days: list[str], rates: dict[str, float], day: str) -> float | None:
    index = bisect_right(days, day) - 1
    return rates[days[index]] if index >= 0 else None


def kind_for(slug: str) -> str:
    collector = (catalog.get_service(slug) or {}).get("collector") or {}
    return "accrued" if collector.get("accrual") == "pool" else "earned"


def _row(record: Record) -> tuple[str, ...]:
    return (
        record.day,
        record.period_start,
        record.kind,
        csv_safe(record.service),
        csv_safe(record.coin),
        fmt(record.amount, 12),
        fmt(record.usd_rate, 12),
        fmt(record.usd_value, 8),
        csv_safe(record.local_currency),
        fmt(record.local_rate, 12),
        fmt(record.local_value, 8),
        csv_safe(record.method),
    )


async def iter_records(
    start: str, end: str, currency: str, rates_from: Callable[[str], Awaitable[dict[str, float]]]
) -> AsyncIterator[Record]:
    # Rows come out in date order, so rates fetched from the first row's day
    # cover every row. A separate oldest-date read could miss a payout saved
    # between that read and the query below.
    fiat: dict[str, float] | None = None
    days: list[str] = []

    async def local_rate(day: str) -> float | None:
        nonlocal fiat, days
        if fiat is None:
            fiat = await rates_from(day)
            days = sorted(fiat)
        return rate_on(days, fiat, day)

    async with (
        aclosing(database.iter_earned_steps(end)) as steps,
        aclosing(database.iter_confirmed_payouts(start, end)) as payouts,
    ):
        step = await anext(steps, None)
        payout = await anext(payouts, None)
        while step is not None or payout is not None:
            if payout is not None and (step is None or payout["detected_at"][:10] < step.date):
                day = payout["detected_at"][:10]
                yield Record(
                    day,
                    "",
                    "payout",
                    payout["platform"],
                    payout["currency"],
                    max(0.0, payout["amount"]),
                    database._usd_rate(payout["currency"], payout["fx_rate_usd"]),
                    currency,
                    await local_rate(day),
                    payout["method"],
                    payout["detected_at"],
                )
                payout = await anext(payouts, None)
            elif step is not None:
                if step.date >= start:
                    yield Record(
                        step.date,
                        step.since,
                        kind_for(step.platform),
                        step.platform,
                        step.currency,
                        step.amount,
                        step.rate,
                        currency,
                        await local_rate(step.date),
                    )
                step = await anext(steps, None)


async def iter_rows(
    start: str, end: str, currency: str, rates_from: Callable[[str], Awaitable[dict[str, float]]]
) -> AsyncIterator[tuple[str, ...]]:
    async with aclosing(iter_records(start, end, currency, rates_from)) as records:
        async for record in records:
            yield _row(record)


def utc_today() -> date:
    """Today in UTC. Tests replace it to freeze the clock."""
    return datetime.now(UTC).date()


def _month_end(day: date) -> date:
    return day.replace(day=calendar.monthrange(day.year, day.month)[1])


def koinly_months_window(start: str, end: str, today: date) -> tuple[str, str] | None:
    """The whole, finished UTC months that a koinly-accrual file holds, or None.

    A later export must repeat each month row's date, coin and amount, or
    Koinly imports both copies and counts the income twice. So the range snaps
    outward to month edges, and two kinds of month are left out:

    * a month that has not ended: today's reading is still being updated;
    * a month that the retention purge can shrink. The purge deletes readings
      RETENTION_DAYS after they are recorded. It keeps each series' newest
      older reading, so a month after the cutoff keeps the reading that its
      first increase starts from.

    A blank start means all history that is still whole.
    """
    cutoff = today - timedelta(days=database.RETENTION_DAYS - 1)
    oldest = _month_end(cutoff) + timedelta(days=1)
    first = max(date.fromisoformat(start).replace(day=1), oldest) if start else oldest
    end_day = date.fromisoformat(end)
    last = _month_end(end_day)
    if last >= today:
        last = end_day.replace(day=1) - timedelta(days=1)
    if first > last:
        return None
    return first.isoformat(), last.isoformat()


def koinly_tag(slug: str) -> str:
    category = (catalog.get_service(slug) or {}).get("category")
    return _KOINLY_TAGS.get(category, _KOINLY_DEFAULT_TAG)


def _worth(record: Record) -> tuple[str, float] | None:
    """Fair market value in the chosen fiat, else in USD, else unknown."""
    if record.local_value is not None:
        return record.local_currency, record.local_value
    if record.usd_value is not None:
        return "USD", record.usd_value
    return None


def _koinly_row(
    date: str, service: str, coin: str, amount: float, worth: tuple[str, float] | None, text: str
) -> tuple[str, ...]:
    return (
        date,
        "",
        "",
        fmt(amount, 12),
        csv_safe(coin),
        "",
        "",
        fmt(worth[1], 8) if worth else "",
        csv_safe(worth[0]) if worth else "",
        koinly_tag(service),
        csv_safe(text),
        "",
    )


def _koinly_time(record: Record) -> str:
    # Koinly reads YYYY-MM-DD HH:mm:ss in UTC. CashPilot stores payout times
    # in UTC; a reading has only its UTC day.
    if _TIMESTAMP.match(record.at):
        return record.at[:19].replace("T", " ")
    return f"{record.day} 00:00:00"


def _koinly_payout(record: Record) -> tuple[str, ...]:
    via = f" via {record.method}" if record.method else ""
    text = f"CashPilot: {record.service} payout{via}"
    return _koinly_row(_koinly_time(record), record.service, record.coin, record.amount, _worth(record), text)


@dataclass
class _Month:
    amount: float = 0.0
    worth: float = 0.0
    currencies: set[str] = field(default_factory=set)
    unpriced: bool = False


def _koinly_months(month: str, groups: dict[tuple[str, str, str], _Month]) -> Iterator[tuple[str, ...]]:
    # Every row of a month carries the same date and span, whatever readings
    # the export saw, so a re-export of a finished month repeats its date,
    # coin and amount.
    first = date.fromisoformat(f"{month}-01")
    last = _month_end(first).isoformat()
    for (service, coin, kind), group in sorted(groups.items()):
        what = "accrued pool credit" if kind == "accrued" else "earnings"
        text = f"CashPilot: {service} {what}, {first.isoformat()} to {last}"
        # A value only when every reading had one in the same currency. A
        # partial sum would understate the month.
        whole = not group.unpriced and len(group.currencies) == 1
        worth = (next(iter(group.currencies)), group.worth) if whole else None
        yield _koinly_row(f"{last} 00:00:00", service, coin, group.amount, worth, text)


async def iter_koinly_rows(
    start: str,
    end: str,
    currency: str,
    rates_from: Callable[[str], Awaitable[dict[str, float]]],
    basis: str,
) -> AsyncIterator[tuple[str, ...]]:
    """Koinly Universal rows for the cash basis (payouts) or the accrual basis (earnings).

    Payouts stay one row each. Earnings readings arrive about once a day per
    service, and Koinly prices its reports by transactions per tax year, so
    they are summed into one row per UTC month, service, coin and kind. Each
    reading is valued on its own day before the sum. The caller passes whole
    months only (koinly_months_window).
    """
    groups: dict[tuple[str, str, str], _Month] = {}
    current = ""
    async with aclosing(iter_records(start, end, currency, rates_from)) as records:
        async for record in records:
            if basis == "cash":
                if record.kind == "payout":
                    yield _koinly_payout(record)
                continue
            if record.kind == "payout":
                continue
            if record.day[:7] != current:
                if groups:
                    for row in _koinly_months(current, groups):
                        yield row
                groups.clear()
                current = record.day[:7]
            group = groups.setdefault((record.service, record.coin, record.kind), _Month())
            group.amount += record.amount
            worth = _worth(record)
            if worth is None:
                group.unpriced = True
            else:
                group.currencies.add(worth[0])
                group.worth += worth[1]
    if groups:
        for row in _koinly_months(current, groups):
            yield row


async def stream_csv(
    start: str,
    end: str,
    currency: str,
    rates_from: Callable[[str], Awaitable[dict[str, float]]],
    export_format: str = "cashpilot",
) -> AsyncGenerator[str]:
    if export_format == "cashpilot":
        header, rows = HEADER, iter_rows(start, end, currency, rates_from)
    else:
        basis = export_format.removeprefix("koinly-")
        header, rows = KOINLY_HEADER, iter_koinly_rows(start, end, currency, rates_from, basis)
    with StringIO() as buffer:
        writer = csv.writer(buffer)
        writer.writerow(header)
        count = 0
        async with aclosing(rows) as rows:
            async for row in rows:
                writer.writerow(row)
                count += 1
                if count == _CHUNK_ROWS:
                    yield buffer.getvalue()
                    buffer.seek(0)
                    buffer.truncate()
                    count = 0
        if buffer.tell():
            yield buffer.getvalue()


async def resume(first: str, chunks: AsyncGenerator[str]) -> AsyncIterator[str]:
    """Send a chunk read ahead, then the rest of the stream."""
    async with aclosing(chunks):
        yield first
        async for chunk in chunks:
            yield chunk
