"""Exercise the owner download and its source data on real SQLite."""

from __future__ import annotations

import csv
import json
import os
import re
import shutil
import subprocess
from contextlib import aclosing
from datetime import UTC, date, datetime, timedelta
from io import StringIO
from pathlib import Path
from unittest.mock import AsyncMock

import httpx
import pytest
import pytest_asyncio
from fastapi import Request
from fastapi.responses import StreamingResponse

from app import auth, catalog, database, exchange_rates, income_export, main

pytestmark = pytest.mark.asyncio
EXPORT = "/api/earnings/income.csv"
EARLIER = "2025-11-13"
SATURDAY = "2025-11-15"
MONDAY = "2025-11-17"


@pytest_asyncio.fixture
async def db(tmp_path, monkeypatch):
    # The URI must work even when a local data directory contains URI punctuation.
    data = tmp_path / "data #1"
    monkeypatch.setattr(database, "DB_DIR", data)
    monkeypatch.setattr(database, "DB_PATH", data / "cashpilot.db")
    await database.init_db()
    yield database
    await database.close_shared()


@pytest_asyncio.fixture
async def client(db):
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=main.app),
        base_url="http://test",
        cookies={auth.SESSION_COOKIE: auth.create_session_token(1, "owner", "owner")},
    ) as client:
        yield client


def csv_rows(response: httpx.Response) -> list[dict[str, str]]:
    assert response.status_code == 200, response.text
    return list(csv.DictReader(StringIO(response.text)))


async def test_owner_download_headers_and_audit(client, db):
    response = await client.get(EXPORT, params={"start": EARLIER, "end": MONDAY})
    assert response.status_code == 200
    assert response.headers["content-type"] == "text/csv; charset=utf-8"
    assert (
        response.headers["content-disposition"]
        == f'attachment; filename="income-{EARLIER}_{MONDAY}-USD-cashpilotclub.csv"'
    )
    assert response.headers["cache-control"] == "no-store"
    assert response.content == (",".join(income_export.HEADER) + "\r\n").encode()
    assert response.text.splitlines()[0] == (
        "date,period_start,kind,service,coin,amount,usd_rate,usd_value,local_currency,local_rate,local_value,method"
    )
    (event,) = await db.get_audit_events()
    assert (event["action"], event["target"], event["outcome"], event["actor"], event["detail"]) == (
        "income_export",
        f"{EARLIER}..{MONDAY}",
        "exported",
        "owner",
        "USD",
    )


@pytest.mark.parametrize(
    ("credential", "status"),
    [("anonymous", 401), ("viewer", 403), ("writer", 403), ("reader", 403), ("fleet", 403), ("admin", 200)],
)
async def test_export_auth(db, monkeypatch, credential, status):
    monkeypatch.setenv("CASHPILOT_READONLY_API_KEY", "test-reader")
    monkeypatch.setenv("CASHPILOT_ADMIN_API_KEY", "test-admin")
    monkeypatch.setattr(auth._fleet_key_mod, "resolve_fleet_key", lambda: "test-fleet")
    headers, cookies = {}, {}
    if credential in {"reader", "fleet", "admin"}:
        headers["Authorization"] = f"Bearer test-{credential}"
    if credential in {"viewer", "writer"}:
        cookies[auth.SESSION_COOKIE] = auth.create_session_token(2, credential, credential)
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=main.app), base_url="http://test", headers=headers, cookies=cookies
    ) as client:
        response = await client.get(EXPORT, params={"start": EARLIER, "end": MONDAY})
    assert response.status_code == status


async def test_blank_dates_use_oldest_income_and_today(client, db):
    await db.upsert_earnings("honeygain", 10, date=SATURDAY)
    await db.add_manual_payout("mysterium", 1, paid_on=EARLIER)
    response = await client.get(EXPORT, params={"start": "", "end": ""})
    assert csv_rows(response)[0]["kind"] == "payout"
    today = datetime.now(UTC).date().isoformat()
    assert response.headers["content-disposition"].endswith(f'{EARLIER}_{today}-USD-cashpilotclub.csv"')


async def test_export_explains_history_limits(client):
    response = await client.get("/payouts")
    assert response.status_code == 200
    assert "Older earnings readings may have been deleted. A past year can be incomplete." in response.text

    guide = (Path(__file__).resolve().parents[1] / "docs" / "income-export.md").read_text()
    assert f"{database.RETENTION_DAYS} days after recording them" in guide
    assert "It keeps each service's last older reading, so it can measure the next increase." in guide
    assert "If more than one source reads the same account, the CSV can count that income more than once." in guide


async def test_baseline_clamp_and_start_filter(client, db):
    dates = [EARLIER, SATURDAY, "2025-11-16", MONDAY]
    for value, day in zip([10, 15, 3, 4], dates, strict=True):
        await db.upsert_earnings("honeygain", value, date=day)
    await db.upsert_earnings("honeygain", 99, date="2025-11-18")
    rows = csv_rows(await client.get(EXPORT, params={"start": SATURDAY, "end": MONDAY}))
    assert [(r["period_start"], r["date"], r["amount"]) for r in rows] == [
        (EARLIER, SATURDAY, "5"),
        ("2025-11-16", MONDAY, "1"),
    ]
    assert csv_rows(await client.get(EXPORT, params={"end": EARLIER})) == []


async def test_running_total_and_two_sources(client, db):
    await db.upsert_earnings("mysterium", 10, "MYST", EARLIER, 0.5, source="desktop", earned=20)
    await db.upsert_earnings("mysterium", 4, "MYST", EARLIER, 0.5, earned=40)
    await db.upsert_earnings("mysterium", 2, "MYST", MONDAY, 0.5, source="desktop", earned=25)
    await db.upsert_earnings("mysterium", 7, "MYST", SATURDAY, 0.5, earned=43)
    rows = csv_rows(await client.get(EXPORT))
    assert [(r["service"], r["date"], r["coin"], r["amount"], r["usd_value"]) for r in rows] == [
        ("mysterium", SATURDAY, "MYST", "3", "1.5"),
        ("mysterium", MONDAY, "MYST", "5", "2.5"),
    ]


async def test_unpriced_steps_and_accrual(client, db):
    assert catalog.get_service("ocean")["collector"]["accrual"] == "pool"
    await db.upsert_earnings("ocean", 0.001, "BTC", EARLIER)
    await db.upsert_earnings("ocean", 0.00112345, "BTC", SATURDAY, 100_000)
    for slug, currency in [("unpriced-pool", "KAS"), ("grass", "GRASS")]:
        for day, amount, rate in [(EARLIER, 10, None), (SATURDAY, 12.5, None), (MONDAY, 13, 0.5)]:
            await db.upsert_earnings(slug, amount, currency, day, rate)

    accrued, unpriced, priced = csv_rows(await client.get(EXPORT))
    assert (accrued["kind"], accrued["amount"], accrued["usd_value"]) == ("accrued", "0.00012345", "12.345")
    assert (unpriced["kind"], unpriced["amount"], unpriced["coin"]) == ("earned", "2.5", "KAS")
    assert (unpriced["usd_rate"], unpriced["usd_value"], unpriced["local_rate"], unpriced["local_value"]) == (
        "",
        "",
        "1",
        "",
    )
    assert (priced["period_start"], priced["amount"], priced["usd_value"]) == (SATURDAY, "0.5", "0.25")


async def test_only_confirmed_payouts_with_recorded_dates_and_rates(client, db):
    await db.add_manual_payout("mysterium", 8, "MYST", 0.25, "crypto", MONDAY)
    await db.add_manual_payout("ocean", 0.00012345, "BTC", None, "wallet", EARLIER)
    await db.add_manual_payout("honeygain", 12.5, "USD", 9, "card", SATURDAY)
    await db.record_probable_payout("earnapp", 99)
    rows = csv_rows(await client.get(EXPORT))
    assert [r["date"] for r in rows] == [EARLIER, SATURDAY, MONDAY]
    assert all(r["period_start"] == "" and r["kind"] == "payout" for r in rows)
    assert [(r["coin"], r["amount"], r["usd_rate"], r["usd_value"], r["method"]) for r in rows] == [
        ("BTC", "0.00012345", "", "", "wallet"),
        ("USD", "12.5", "1", "12.5", "card"),
        ("MYST", "8", "0.25", "2", "crypto"),
    ]


async def test_earnings_and_payouts_share_one_date_order(client, db):
    await db.upsert_earnings("earnapp", 10, date=EARLIER)
    await db.upsert_earnings("earnapp", 12, date=MONDAY)
    await db.upsert_earnings("honeygain", 20, date=EARLIER)
    await db.upsert_earnings("honeygain", 23, date=SATURDAY)
    sunday = "2025-11-16"
    await db.add_manual_payout("earnapp", 4, paid_on=sunday)
    await db.add_manual_payout("honeygain", 5, paid_on=EARLIER)

    rows = csv_rows(await client.get(EXPORT, params={"start": EARLIER, "end": MONDAY}))
    assert [(r["date"], r["kind"], r["service"]) for r in rows] == [
        (EARLIER, "payout", "honeygain"),
        (SATURDAY, "earned", "honeygain"),
        (sunday, "payout", "earnapp"),
        (MONDAY, "earned", "earnapp"),
    ]


async def test_cointracking_example_maps_a_payout(client, db):
    await db.add_manual_payout("mysterium", 8, "MYST", 0.25, "crypto", MONDAY)
    (payout,) = csv_rows(await client.get(EXPORT))

    guide = (Path(__file__).resolve().parents[1] / "docs" / "income-export.md").read_text()
    cointracking = guide.split("### CoinTracking", 1)[1]
    example = cointracking.split("```csv\n", 1)[1].split("\n```", 1)[0]
    (row,) = csv.DictReader(StringIO(example))
    assert row == {
        "Type": "Income",
        "Buy Amount": payout["amount"],
        "Buy Currency": payout["coin"],
        "Sell Amount": "",
        "Sell Currency": "",
        "Fee": "",
        "Fee Currency": "",
        "Exchange": "",
        "Trade-Group": "",
        "Comment": payout["service"],
        "Date": datetime.fromisoformat(payout["date"]).strftime("%d.%m.%Y %H:%M:%S"),
    }


async def test_weekend_uses_previous_business_day(client, db, monkeypatch):
    fetch = AsyncMock(return_value={EARLIER: 0.9, MONDAY: 0.91})
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    await db.upsert_earnings("honeygain", 7, date=EARLIER)
    await db.upsert_earnings("honeygain", 9, date=SATURDAY)
    await db.add_manual_payout("mysterium", 8, "MYST", 0.25, "crypto", MONDAY)
    earned, payout = csv_rows(await client.get(EXPORT, params={"start": SATURDAY, "end": MONDAY, "currency": "EUR"}))
    assert [(r["usd_value"], r["local_currency"], r["local_rate"], r["local_value"]) for r in [earned, payout]] == [
        ("2", "EUR", "0.9", "1.8"),
        ("2", "EUR", "0.91", "1.82"),
    ]
    fetch.assert_awaited_once_with("EUR", SATURDAY, MONDAY)


async def test_fiat_rates_only_need_to_cover_saved_history(client, db, monkeypatch):
    await db.upsert_earnings("honeygain", 7, date=EARLIER)
    await db.upsert_earnings("honeygain", 9, date=MONDAY)
    fetch = AsyncMock(return_value={EARLIER: 0.9, MONDAY: 0.91})
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)

    response = await client.get(EXPORT, params={"start": "1998-12-30", "end": MONDAY, "currency": "EUR"})
    (earned,) = csv_rows(response)
    assert earned["local_value"] == "1.82"
    assert response.headers["content-disposition"].endswith(f'1998-12-30_{MONDAY}-EUR-cashpilotclub.csv"')
    fetch.assert_awaited_once_with("EUR", MONDAY, MONDAY)


async def test_empty_history_needs_no_rates(client, db, monkeypatch):
    fetch = AsyncMock()
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    response = await client.get(EXPORT, params={"start": EARLIER, "end": MONDAY, "currency": "EUR"})
    assert csv_rows(response) == []
    fetch.assert_not_called()


@pytest.mark.parametrize(
    "params",
    [
        {"start": MONDAY, "end": EARLIER},
        {"start": "2026-13-01"},
        {"start": "2025-11-15\n"},
        {"end": "2025-02-30"},
        {"end": "9999-12-31"},
        {"currency": "eur1"},
    ],
)
async def test_bad_query_does_not_request_rates_or_export(client, db, monkeypatch, params):
    fetch = AsyncMock()
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    response = await client.get(EXPORT, params=params)
    assert response.status_code == 400
    assert response.json()["detail"]
    assert await db.get_audit_events() == []
    fetch.assert_not_called()


@pytest.mark.parametrize(("unknown", "status"), [(False, 502), (True, 400)])
async def test_rate_failure_precedes_audit_and_stream(client, db, monkeypatch, unknown, status):
    fetch = AsyncMock(return_value=None, side_effect=exchange_rates.UnknownFiat("EUR") if unknown else None)
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    await db.add_manual_payout("mysterium", 1, paid_on=EARLIER)
    response = await client.get(EXPORT, params={"currency": "EUR"})
    assert response.status_code == status
    assert "content-disposition" not in response.headers
    assert await db.get_audit_events() == []


async def test_failed_audit_does_not_start_download(db, monkeypatch):
    monkeypatch.setattr(db, "add_audit_event", AsyncMock(side_effect=RuntimeError("audit unavailable")))
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=main.app, raise_app_exceptions=False),
        base_url="http://test",
        cookies={auth.SESSION_COOKIE: auth.create_session_token(1, "owner", "owner")},
    ) as client:
        response = await client.get(EXPORT)
    assert response.status_code == 500
    assert "content-disposition" not in response.headers


async def test_dangerous_fields_stay_text(client, db):
    response = await client.post(
        "/api/earnings/payouts",
        json={"platform": "honeygain", "amount": 1, "currency": "=1+1", "method": "@SUM(A1)", "date": EARLIER},
    )
    assert response.status_code == 200, response.text
    await db.add_manual_payout("mysterium", 1, "-MYST", None, "+word", SATURDAY)
    await db.add_manual_payout("ocean", 1, "\tBTC", None, "\rlabel", MONDAY)
    await db.add_manual_payout("earnapp", 1, "\nGBP", None, "  ＝word", "2025-11-18")
    rows = csv_rows(await client.get(EXPORT))
    assert [(r["coin"], r["method"]) for r in rows] == [
        ("'=1+1", "'@SUM(A1)"),
        ("'-MYST", "'+word"),
        ("'\tBTC", "'\rlabel"),
        ("'\nGBP", "'  ＝word"),
    ]


async def test_priced_export_agrees_with_dashboard(client, db):
    for day, balance, coin, rate in [
        (EARLIER, 10, "USD", 10),
        ("2025-11-14", 12, "USD", 10),
        (SATURDAY, 8, "MYST", 0.25),
        ("2025-11-16", 4, "MYST", 0.25),
        (MONDAY, 5, "MYST", 0.5),
    ]:
        await db.upsert_earnings("mysterium", balance, coin, day, rate)
    async with await db._get_db() as conn:
        per_day, unpriced = await db._usd_earned_per_date(conn)
    rows = csv_rows(await client.get(EXPORT))
    assert not unpriced
    assert {r["date"]: float(r["usd_value"]) for r in rows} == pytest.approx(
        {day: amount for day, amount in per_day.items() if amount}
    )
    assert per_day == {"2025-11-14": 2.0, "2025-11-16": 0.0, MONDAY: 0.5}


async def test_large_download_streams_chunks(db):
    start = date(2025, 1, 1)
    await db.upsert_earnings_many(
        [
            {
                "platform": "honeygain",
                "source": f"client-{source}",
                "balance": day,
                "currency": "USD",
                "date": (start + timedelta(days=day)).isoformat(),
            }
            for source in range(25)
            for day in range(200)
        ]
    )
    session = auth.create_session_token(1, "owner", "owner")
    request = Request({"type": "http", "headers": [(b"cookie", f"{auth.SESSION_COOKIE}={session}".encode())]})
    response = await main.api_income_csv(request)
    assert isinstance(response, StreamingResponse)
    chunks = [chunk async for chunk in response.body_iterator]
    assert len(chunks) == 10
    assert sum(chunk.count("\r\n") for chunk in chunks) == 1 + 25 * 199


async def test_usd_does_not_open_http_client(monkeypatch):
    def fail(**kwargs):
        pytest.fail("USD parity should not need network access")

    monkeypatch.setattr(exchange_rates.httpx, "AsyncClient", fail)
    assert await exchange_rates.fetch_daily_fiat_rates("USD", EARLIER, MONDAY) == {EARLIER: 1.0}


async def test_frankfurter_requests_one_series(monkeypatch):
    def reply(request):
        assert request.url.host == "api.frankfurter.dev"
        assert request.url.path == f"/v1/{SATURDAY}..{MONDAY}"
        assert dict(request.url.params) == {"from": "USD", "to": "EUR"}
        return httpx.Response(200, json={"base": "USD", "rates": {EARLIER: {"EUR": 0.9}, MONDAY: {"EUR": 0.91}}})

    http_client = httpx.AsyncClient

    def factory(**kwargs):
        return http_client(transport=httpx.MockTransport(reply), **kwargs)

    monkeypatch.setattr(exchange_rates.httpx, "AsyncClient", factory)
    assert await exchange_rates.fetch_daily_fiat_rates("EUR", SATURDAY, MONDAY) == {EARLIER: 0.9, MONDAY: 0.91}


@pytest.mark.parametrize(
    ("status", "rates"),
    [
        (404, {}),
        (503, {}),
        (200, {}),
        (200, {EARLIER: {"EUR": -1}}),
        (200, {MONDAY: {"EUR": 0.91}}),
    ],
)
async def test_frankfurter_refuses_unusable_responses(monkeypatch, status, rates):
    def reply(request):
        return httpx.Response(status, json={"base": "USD", "rates": rates})

    http_client = httpx.AsyncClient

    def factory(**kwargs):
        return http_client(transport=httpx.MockTransport(reply), **kwargs)

    monkeypatch.setattr(exchange_rates.httpx, "AsyncClient", factory)
    if status == 404:
        with pytest.raises(exchange_rates.UnknownFiat):
            await exchange_rates.fetch_daily_fiat_rates("EUR", SATURDAY, MONDAY)
    else:
        assert await exchange_rates.fetch_daily_fiat_rates("EUR", SATURDAY, MONDAY) is None


@pytest.mark.parametrize(
    ("outcome", "reason"),
    [
        (httpx.ReadTimeout("secret body"), "ReadTimeout"),
        (httpx.Response(503, text="secret body"), "HTTP 503"),
        (httpx.Response(200, text="secret body"), "JSONDecodeError"),
        (httpx.Response(200, json={"base": "EUR", "rates": {}, "note": "secret body"}), "base is not USD"),
        (httpx.Response(200, json={"base": "USD", "rates": {EARLIER: {"EUR": -1}}, "note": "secret body"}), "bad rate"),
        (httpx.Response(200, json={"base": "USD", "rates": {MONDAY: {"EUR": 0.91}}, "note": "secret body"}), "cover"),
    ],
)
async def test_frankfurter_failure_logs_reason_without_body(monkeypatch, caplog, outcome, reason):
    def reply(request):
        if isinstance(outcome, Exception):
            raise outcome
        return outcome

    http_client = httpx.AsyncClient

    def factory(**kwargs):
        return http_client(transport=httpx.MockTransport(reply), **kwargs)

    monkeypatch.setattr(exchange_rates.httpx, "AsyncClient", factory)
    with caplog.at_level("WARNING", logger=exchange_rates.__name__):
        assert await exchange_rates.fetch_daily_fiat_rates("EUR", SATURDAY, MONDAY) is None
    (record,) = [r for r in caplog.records if r.name == exchange_rates.__name__]
    assert record.levelname == "WARNING"
    assert "EUR" in record.getMessage() and reason in record.getMessage()
    assert "secret" not in caplog.text


async def test_payout_confirmed_before_the_stream_opens_is_exported(client, db, monkeypatch):
    # The oldest saved date is MONDAY when the request starts. A past-dated payout
    # commits after every other read and just before the payout query opens.
    await db.add_manual_payout("honeygain", 12.5, "USD", 1, "card", MONDAY)
    query = database.iter_confirmed_payouts

    async def late_payout(start, end):
        await db.add_manual_payout("mysterium", 8, "MYST", 0.25, "crypto", SATURDAY)
        async with aclosing(query(start, end)) as rows:
            async for row in rows:
                yield row

    fetch = AsyncMock(return_value={EARLIER: 0.9, MONDAY: 0.91})
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    monkeypatch.setattr(database, "iter_confirmed_payouts", late_payout)
    response = await client.get(EXPORT, params={"start": EARLIER, "end": MONDAY, "currency": "EUR"})
    assert [(r["date"], r["service"], r["local_rate"]) for r in csv_rows(response)] == [
        (SATURDAY, "mysterium", "0.9"),
        (MONDAY, "honeygain", "0.91"),
    ]
    fetch.assert_awaited_once_with("EUR", SATURDAY, MONDAY)
    assert response.headers["content-disposition"].endswith(f'{EARLIER}_{MONDAY}-EUR-cashpilotclub.csv"')


KOINLY = Path(__file__).resolve().parent / "fixtures" / "koinly"
KOINLY_RATES = {"2025-10-30": 0.9, "2025-11-14": 0.92, "2025-12-01": 0.95}
# After the fixture's last month and well inside the retention window.
FROZEN_TODAY = date(2026, 1, 15)


def freeze_today(monkeypatch, today: date = FROZEN_TODAY) -> None:
    monkeypatch.setattr(income_export, "utc_today", lambda: today)


async def _invented_history(db):
    """Made-up earnings across four categories, three coins and an unpriced stretch."""
    for day, balance in [("2025-10-30", 10), ("2025-11-03", 11.5), ("2025-11-20", 13), ("2025-12-02", 14)]:
        await db.upsert_earnings("honeygain", balance, date=day)
    for day, balance, rate in [("2025-11-01", 20, 0.2), ("2025-11-10", 25, 0.25), ("2025-11-25", 28, None)]:
        await db.upsert_earnings("mysterium", balance, "MYST", day, rate)
    await db.upsert_earnings("ocean", 0.001, "BTC", "2025-11-01", 100_000)
    await db.upsert_earnings("ocean", 0.0015, "BTC", "2025-11-15", 100_000)
    await db.upsert_earnings("presearch", 100, "PRE", "2025-11-28", 0.01)
    await db.upsert_earnings("presearch", 140, "PRE", "2025-12-03", 0.012)
    await db.add_manual_payout("mysterium", 8, "MYST", 0.25, "crypto", "2025-11-17")
    await db.add_manual_payout("honeygain", 12.5, "USD", None, "paypal", "2025-11-18")
    await db.add_manual_payout("ocean", 0.0001, "BTC", None, "wallet", "2025-12-01")


def _golden(name: str) -> bytes:
    # csv.writer ends rows with CRLF; the golden files are stored with LF.
    return (KOINLY / name).read_bytes().replace(b"\n", b"\r\n")


@pytest.mark.parametrize(
    ("export_format", "golden"), [("koinly-accrual", "universal-accrual.csv"), ("koinly-cash", "universal-cash.csv")]
)
async def test_koinly_universal_matches_golden(client, db, monkeypatch, export_format, golden):
    freeze_today(monkeypatch)
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", AsyncMock(return_value=KOINLY_RATES))
    await _invented_history(db)
    params = {"start": "2025-11-01", "end": "2025-12-31", "currency": "EUR", "format": export_format}
    response = await client.get(EXPORT, params=params)
    assert response.status_code == 200, response.text
    assert response.content == _golden(golden)
    assert response.headers["content-disposition"] == (
        f'attachment; filename="{export_format}-2025-11-01_2025-12-31-EUR-cashpilotclub.csv"'
    )
    # The brand is in the filename only: the golden comparison above keeps every
    # byte of the file as it was, so no row was added for it.
    assert b"cashpilotclub" not in response.content.lower()
    (event,) = await db.get_audit_events()
    assert (event["target"], event["detail"]) == ("2025-11-01..2025-12-31", f"EUR {export_format}")


async def test_koinly_header_is_the_universal_template(client, monkeypatch):
    freeze_today(monkeypatch)
    for export_format in ("koinly-cash", "koinly-accrual"):
        response = await client.get(EXPORT, params={"format": export_format})
        assert response.status_code == 200
        assert response.text == (
            "Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,"
            "Net Worth Amount,Net Worth Currency,Tag,Description,TxHash\r\n"
        )


async def test_koinly_months_sum_values_of_each_day(client, db, monkeypatch):
    # A month row sums the readings, each valued at its own day's rate, so a
    # fully priced month agrees with the CashPilot CSV.
    freeze_today(monkeypatch)
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", AsyncMock(return_value=KOINLY_RATES))
    await _invented_history(db)
    params = {"start": "2025-11-01", "end": "2025-12-31", "currency": "EUR"}
    plain = [r for r in csv_rows(await client.get(EXPORT, params=params)) if r["kind"] != "payout"]
    koinly = csv_rows(await client.get(EXPORT, params={**params, "format": "koinly-accrual"}))
    groups: dict[tuple[str, str, str], list[dict[str, str]]] = {}
    for r in plain:
        groups.setdefault((r["date"][:7], r["service"], r["coin"]), []).append(r)
    assert len(koinly) == len(groups) < len(plain)
    for row in koinly:
        group = groups[(row["Date"][:7], row["Description"].split()[1], row["Received Currency"])]
        assert float(row["Received Amount"]) == pytest.approx(sum(float(r["amount"]) for r in group))
        values = [r["local_value"] for r in group]
        if all(values):
            assert float(row["Net Worth Amount"]) == pytest.approx(sum(map(float, values)))
        else:
            assert row["Net Worth Amount"] == row["Net Worth Currency"] == ""


async def test_koinly_month_with_mixed_worth_currencies_has_no_value(client, db, monkeypatch):
    # Before the first fiat rate a reading is valued in USD. A month that mixes
    # USD and EUR values gets no total, rather than a sum of two currencies.
    freeze_today(monkeypatch)
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", AsyncMock(return_value={"2025-11-20": 0.9}))
    await db.upsert_earnings("honeygain", 10, date="2025-11-01")
    await db.upsert_earnings("honeygain", 12, date="2025-11-10")
    await db.upsert_earnings("honeygain", 15, date="2025-11-20")
    (row,) = csv_rows(await client.get(EXPORT, params={"currency": "EUR", "format": "koinly-accrual"}))
    assert (row["Date"], row["Received Amount"], row["Net Worth Amount"], row["Net Worth Currency"]) == (
        "2025-11-30 00:00:00",
        "5",
        "",
        "",
    )


async def test_koinly_falls_back_to_usd_worth_before_the_first_fiat_rate(client, db, monkeypatch):
    freeze_today(monkeypatch)
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", AsyncMock(return_value={"2025-12-01": 0.9}))
    await db.upsert_earnings("honeygain", 10, date="2025-11-01")
    await db.upsert_earnings("honeygain", 12, date="2025-11-10")
    await db.upsert_earnings("honeygain", 15, date="2025-11-20")
    (row,) = csv_rows(await client.get(EXPORT, params={"currency": "EUR", "format": "koinly-accrual"}))
    assert (row["Received Amount"], row["Net Worth Amount"], row["Net Worth Currency"]) == ("5", "5", "USD")


WINDOW_CASES = [
    # Mid-month: the range snaps out to the 1st, the open month drops.
    ("2026-03-10", "2026-11-15", date(2026, 11, 15), ("2026-03-01", "2026-10-31")),
    # A month that ends today is not finished: today's reading still changes.
    ("2026-09-01", "2026-10-31", date(2026, 10, 31), ("2026-09-01", "2026-09-30")),
    # All history: the oldest month that the purge cannot shrink.
    ("", "2026-11-29", date(2026, 11, 29), ("2025-11-01", "2026-10-31")),
    # An arbitrary range that crosses a year snaps out to whole months on both ends.
    ("2025-04-06", "2026-04-05", date(2026, 5, 1), ("2025-04-01", "2026-04-30")),
    # A finished month in the past keeps its own end.
    ("2025-11-15", "2025-11-20", date(2026, 1, 15), ("2025-11-01", "2025-11-30")),
    # The purge bound moves the start forward.
    ("2025-01-01", "2025-12-31", date(2026, 11, 29), ("2025-11-01", "2025-12-31")),
    # No month has ended yet.
    ("2026-11-01", "2026-11-15", date(2026, 11, 15), None),
    # Every month in the range is past retention.
    ("2024-01-01", "2024-12-31", date(2026, 11, 29), None),
]


@pytest.mark.parametrize(("start", "end", "today", "window"), WINDOW_CASES)
async def test_koinly_months_window(start, end, today, window):
    assert income_export.koinly_months_window(start, end, today) == window


_WINDOW_HARNESS = """
const [path, cases] = process.argv.slice(1);
const src = require("fs").readFileSync(path, "utf8");
const body = src.slice(src.indexOf("function utcDay"), src.indexOf("function updateKoinlyNote"));
const f = new Function(body + "; return {utcDay, koinlyWindow, isoDay};")();
console.log(JSON.stringify(JSON.parse(cases).map(([s, e, t]) => {
  const w = f.koinlyWindow(f.utcDay(s), f.utcDay(e), f.utcDay(t), Number(process.env.DAYS));
  return w.empty ? null : [f.isoDay(w.first), f.isoDay(w.last)];
})));
"""


async def test_payouts_page_computes_the_same_window():
    # The page's note must name the months the server will write.
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    cases = [[start, end, today.isoformat()] for start, end, today, _ in WINDOW_CASES]
    template = Path(__file__).resolve().parents[1] / "app" / "templates" / "payouts.html"
    out = subprocess.run(
        [node, "-e", _WINDOW_HARNESS, str(template), json.dumps(cases)],
        capture_output=True,
        text=True,
        check=True,
        env={**os.environ, "DAYS": str(database.RETENTION_DAYS)},
    )
    assert json.loads(out.stdout) == [list(window) if window else None for *_, window in WINDOW_CASES]


_NOTE_HARNESS = """
const [templatePath, localePath] = process.argv.slice(1);
const fs = require("fs");
const src = fs.readFileSync(templatePath, "utf8");
const messages = JSON.parse(fs.readFileSync(localePath, "utf8"));
const body = src.slice(src.indexOf("function utcDay"), src.indexOf("document.addEventListener('DOMContentLoaded'"));
const note = {dataset: {retentionDays: process.env.DAYS}, textContent: "", hidden: true};
const document = {getElementById: () => note};
const values = {start: "2024-01-01", end: "2024-12-31", format: "koinly-accrual"};
const form = {elements: {namedItem: name => ({value: values[name]})}};
const t = (key, args) => messages[key].replace(/\\{(\\w+)\\}/g, (_, name) => args[name]);
new Function("document", "t", body + "; return updateKoinlyNote;")(document, t)(form);
console.log(note.textContent);
"""


async def test_payouts_note_says_which_deletion_can_shrink_purged_months():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    root = Path(__file__).resolve().parents[1]
    out = subprocess.run(
        [node, "-e", _NOTE_HARNESS, str(root / "app/templates/payouts.html"), str(root / "app/i18n/en.json")],
        capture_output=True,
        text=True,
        check=True,
        env={**os.environ, "DAYS": str(database.RETENTION_DAYS)},
    )
    assert (
        f"Left out: 2024-01/2024-12 (the {database.RETENTION_DAYS}-day deletion can remove some of their readings)."
        in out.stdout
    )


_FORMAT_NOTE_HARNESS = _NOTE_HARNESS.replace('format: "koinly-accrual"', "format: process.env.FORMAT").replace(
    "console.log(note.textContent);", "console.log(JSON.stringify({text: note.textContent, hidden: note.hidden}));"
)


@pytest.mark.parametrize("export_format", ["koinly-cash", "cashpilot"])
async def test_the_cash_file_says_it_holds_only_confirmed_payouts(export_format):
    """F82: an empty cash file came with no word on why it held only the header."""
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    root = Path(__file__).resolve().parents[1]
    out = subprocess.run(
        [node, "-e", _FORMAT_NOTE_HARNESS, str(root / "app/templates/payouts.html"), str(root / "app/i18n/en.json")],
        capture_output=True,
        text=True,
        check=True,
        env={**os.environ, "DAYS": str(database.RETENTION_DAYS), "FORMAT": export_format},
    )
    note = json.loads(out.stdout)
    if export_format == "koinly-cash":
        assert note["hidden"] is False
        assert "one row for each confirmed payout" in note["text"]
        assert "only the column names" in note["text"]
    else:
        assert note["hidden"] is True


async def test_koinly_open_month_waits_until_it_ends(client, db, monkeypatch):
    for day, balance in [("2025-10-01", 1), ("2025-10-20", 2), ("2025-11-05", 4), ("2025-11-30", 7)]:
        await db.upsert_earnings("honeygain", balance, date=day)
    freeze_today(monkeypatch, date(2025, 11, 30))
    rows = csv_rows(await client.get(EXPORT, params={"start": "2025-10-01", "format": "koinly-accrual"}))
    assert [(r["Date"], r["Received Amount"]) for r in rows] == [("2025-10-31 00:00:00", "1")]

    freeze_today(monkeypatch, date(2025, 12, 1))
    rows = csv_rows(await client.get(EXPORT, params={"start": "2025-10-01", "format": "koinly-accrual"}))
    assert [(r["Date"], r["Received Amount"]) for r in rows] == [
        ("2025-10-31 00:00:00", "1"),
        ("2025-11-30 00:00:00", "5"),
    ]


async def test_koinly_reexport_of_a_finished_month_repeats_it_exactly(client, db, monkeypatch):
    # Koinly skips a row that matches one it already has. A part-month export
    # followed by a whole-month export must therefore give the same bytes.
    freeze_today(monkeypatch, date(2025, 12, 15))
    days = ["2025-10-31", "2025-11-05", "2025-11-12", "2025-11-18", "2025-11-25", "2025-11-30", "2025-12-02"]
    for balance, day in enumerate(days):
        await db.upsert_earnings("honeygain", balance * 1.5, date=day)
        await db.upsert_earnings("mysterium", balance * 2, "MYST", day, 0.25 if balance % 2 else None)
    part = await client.get(EXPORT, params={"start": "2025-11-15", "end": "2025-11-20", "format": "koinly-accrual"})
    whole = await client.get(EXPORT, params={"start": "2025-11-01", "end": "2025-11-30", "format": "koinly-accrual"})
    assert part.status_code == whole.status_code == 200
    assert part.content == whole.content
    assert len(csv_rows(whole)) == 2


async def _recorded_days_ago(db, platform: str, day: str, days_ago: int) -> None:
    async with await db._get_db() as conn:
        await conn.execute(
            "UPDATE earnings SET created_at = datetime('now', ?) WHERE platform = ? AND date = ?",
            (f"-{days_ago} days", platform, day),
        )
        await conn.commit()


async def test_koinly_month_survives_the_purge_of_its_opening_reading(client, db, monkeypatch):
    # The service skipped the end of December, so January's first increase
    # starts from 12-20. On the export's clock 12-20 is past retention and the
    # purge runs between two exports of January. Both must give the same bytes.
    freeze_today(monkeypatch, date(2027, 1, 25))
    readings = [("2025-12-20", 10, 401), ("2026-01-05", 12, 385), ("2026-01-20", 15, 370), ("2026-02-03", 16, 356)]
    for day, balance, days_ago in readings:
        await db.upsert_earnings("honeygain", balance, date=day)
        await _recorded_days_ago(db, "honeygain", day, days_ago)
    params = {"start": "2026-01-01", "end": "2026-01-31", "format": "koinly-accrual"}
    before = await client.get(EXPORT, params=params)
    assert [r["Received Amount"] for r in csv_rows(before)] == ["5"]
    await db.purge_old_data()
    after = await client.get(EXPORT, params=params)
    assert after.content == before.content


async def test_koinly_accrual_without_a_finished_month_is_refused(client, db, monkeypatch):
    freeze_today(monkeypatch, date(2025, 11, 20))
    fetch = AsyncMock()
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    response = await client.get(EXPORT, params={"start": "2025-11-01", "end": "2025-11-20", "format": "koinly-accrual"})
    assert response.status_code == 400
    assert response.json()["detail"] == (
        "No whole, finished UTC month in this range can go in the file. The current month is left out until it"
        " ends, and a month is left out if the 400-day deletion can remove one of its readings."
    )
    assert await db.get_audit_events() == []
    fetch.assert_not_called()


async def test_koinly_payout_keeps_its_recorded_time(client, db):
    async with await db._get_db() as conn:
        await conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) "
            "VALUES ('kryptex-pearl', 2, 'PRL', 0.5, 1, '', '2025-11-17 21:04:33')"
        )
        await conn.commit()
    (row,) = csv_rows(await client.get(EXPORT, params={"format": "koinly-cash"}))
    assert (row["Date"], row["Tag"], row["Description"], row["Net Worth Amount"]) == (
        "2025-11-17 21:04:33",
        "mining",
        "CashPilot: kryptex-pearl payout",
        "1",
    )


async def test_koinly_tags_follow_the_catalog_category():
    assert income_export.koinly_tag("ocean") == "mining"
    assert income_export.koinly_tag("presearch") == "reward"
    assert income_export.koinly_tag("honeygain") == "other income"
    assert income_export.koinly_tag("storj") == "other income"
    assert income_export.koinly_tag("not-in-the-catalog") == "other income"


async def test_koinly_fields_stay_text(client, db):
    await db.add_manual_payout("mysterium", 1, "=MYST", None, "@cmd", SATURDAY)
    (row,) = csv_rows(await client.get(EXPORT, params={"format": "koinly-cash"}))
    assert row["Received Currency"] == "'=MYST"
    assert row["Description"] == "CashPilot: mysterium payout via @cmd"


async def test_unknown_format_is_refused(client, db, monkeypatch):
    fetch = AsyncMock()
    monkeypatch.setattr(exchange_rates, "fetch_daily_fiat_rates", fetch)
    response = await client.get(EXPORT, params={"format": "koinly"})
    assert response.status_code == 400
    assert "koinly-cash" in response.json()["detail"]
    assert await db.get_audit_events() == []
    fetch.assert_not_called()


async def test_payouts_page_offers_koinly_and_says_not_tax_advice(client):
    response = await client.get("/payouts")
    assert response.status_code == 200
    assert 'id="income-export"' in response.text
    assert '<option value="koinly-cash">' in response.text
    assert '<option value="koinly-accrual">' in response.text
    assert "This export is not tax advice." in response.text
    # The tax tools sit at the download button, as referral links with their disclosure.
    assert "https://koinly.io/?via=FFF185D5" in response.text
    assert "https://coinledger.io?fpr=yzipn7" in response.text
    assert "https://cointracking.info?ref=G962413" in response.text
    assert "CashPilot Club earns a commission on paid plans, at no extra cost to you." in response.text
    assert (
        f'<p class="income-export-note" id="koinly-window-note" data-retention-days="{database.RETENTION_DAYS}"'
        ' aria-live="polite" hidden></p>'
    ) in response.text

    guide = (Path(__file__).resolve().parents[1] / "docs" / "income-export.md").read_text()
    assert "## Koinly file" in guide
    assert "This export is not tax advice." in guide
    assert "https://koinly.io/?via=FFF185D5" in guide
    # Never a plain koinly.io link beside the referral one, in English or any translation:
    # every koinly.io URL (Koinly's support site aside) must be the referral link.
    translated_pages = sorted((Path(__file__).resolve().parents[1] / "docs" / "i18n").glob("*/income-export.md"))
    assert translated_pages
    for page_text, page in [(guide, "docs/income-export.md")] + [(p.read_text(), p) for p in translated_pages]:
        links = re.findall(r"https?://(?:www\.)?koinly\.io[^\s)\]>\"']*", page_text)
        assert links, page
        assert all(u == "https://koinly.io/?via=FFF185D5" for u in links), (page, links)
    assert "https://cointracking.info?ref=G962413" in guide


async def test_koinly_docs_example_is_the_golden_file():
    guide = (Path(__file__).resolve().parents[1] / "docs" / "income-export.md").read_text()
    koinly = guide.split("## Koinly file", 1)[1]
    example = koinly.split("```csv\n", 1)[1].split("\n```", 1)[0]
    assert example + "\n" == (KOINLY / "universal-cash.csv").read_text()
