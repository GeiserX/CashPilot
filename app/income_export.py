"""Income rows and the CSV download format."""

from __future__ import annotations

import csv
import math
from bisect import bisect_right
from collections.abc import AsyncGenerator, AsyncIterator, Awaitable, Callable
from contextlib import aclosing
from datetime import date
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


def _row(
    day: str,
    period_start: str,
    kind: str,
    service: str,
    coin: str,
    amount: float,
    usd_rate: float | None,
    local_currency: str,
    local_rate: float | None,
    method: str = "",
) -> tuple[str, ...]:
    usd_value = amount * usd_rate if usd_rate is not None else None
    local_value = usd_value * local_rate if usd_value is not None and local_rate is not None else None
    return (
        day,
        period_start,
        kind,
        csv_safe(service),
        csv_safe(coin),
        fmt(amount, 12),
        fmt(usd_rate, 12),
        fmt(usd_value, 8),
        csv_safe(local_currency),
        fmt(local_rate, 12),
        fmt(local_value, 8),
        csv_safe(method),
    )


async def iter_rows(
    start: str, end: str, currency: str, rates_from: Callable[[str], Awaitable[dict[str, float]]]
) -> AsyncIterator[tuple[str, ...]]:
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
                yield _row(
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
                )
                payout = await anext(payouts, None)
            elif step is not None:
                if step.date >= start:
                    yield _row(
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


async def stream_csv(
    start: str, end: str, currency: str, rates_from: Callable[[str], Awaitable[dict[str, float]]]
) -> AsyncGenerator[str]:
    with StringIO() as buffer:
        writer = csv.writer(buffer)
        writer.writerow(HEADER)
        count = 0
        async with aclosing(iter_rows(start, end, currency, rates_from)) as rows:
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
