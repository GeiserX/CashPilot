"""Multiple machines can report one provider balance on the same UTC day."""

from datetime import UTC, datetime, timedelta

import pytest
import pytest_asyncio

from app import database, payouts


@pytest_asyncio.fixture
async def local_db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    yield
    await database.close_shared()


async def seed_balances():
    await database.init_db()
    today = datetime.now(UTC).date()
    rows = [
        {"platform": "grass", "source": source, "date": (today - timedelta(days=offset)).isoformat(), "balance": amount}
        for offset in range(3, -1, -1)
        for source, amount in [("desktop", 13.4 - offset), ("server", 13 - offset)]
    ]
    # A late import of an older day must not replace today's balance.
    rows.append({"platform": "grass", "source": "old", "date": (today - timedelta(days=4)).isoformat(), "balance": 9})
    await database.upsert_earnings_many(rows)


@pytest.mark.asyncio
async def test_total_counts_one_current_balance_per_platform(local_db):
    await seed_balances()
    await database.upsert_earnings_many([{"platform": "other", "balance": 5}])
    assert (await database.get_earnings_dashboard_summary())["total"] == 18


@pytest.mark.asyncio
async def test_currency_change_drops_old_usd_balance(local_db):
    await seed_balances()
    yesterday = (datetime.now(UTC).date() - timedelta(days=1)).isoformat()
    await database.upsert_earnings_many(
        [
            {"platform": "pool", "balance": 50, "date": yesterday},
            {"platform": "pool", "balance": 1, "currency": "XMR", "fx_rate_usd": 200},
        ]
    )
    # The API adds the converted non-USD balance separately.
    assert (await database.get_earnings_dashboard_summary())["total"] == 13


@pytest.mark.asyncio
async def test_breakdown_has_one_row_and_one_previous_day(local_db):
    await seed_balances()
    await database.upsert_earnings_many([{"platform": "other", "balance": 5}])
    rows = await database.get_earnings_per_service()
    assert [(r["platform"], r["balance"], r["prev_balance"]) for r in rows] == [
        ("grass", 13, 12),
        ("other", 5, 0),
    ]


@pytest.mark.asyncio
async def test_projection_uses_one_balance_per_day(local_db):
    await seed_balances()
    history = await database.get_balance_history("grass", days=3)
    assert payouts.daily_rate(history) == pytest.approx(1)
    assert [row["balance"] for row in history] == [10, 11, 12, 13]
    assert history[-1]["balance"] == await database.get_latest_balance("grass")


@pytest.mark.asyncio
async def test_late_import_does_not_hide_settlement_earnings(local_db):
    await database.init_db()
    today = datetime.now(UTC).date()
    for i, balance in enumerate([10, 1, 2]):
        day = (today - timedelta(days=2 - i)).isoformat()
        await database.upsert_earnings("node", balance, date=day, earned=10 + i)
        await database.upsert_earnings_many(
            [{"platform": "node", "source": "mac", "date": day, "balance": balance + 0.1}]
        )
    # Legacy imports keep the newest id. Only an explicit owner decision
    # establishes that the two observations describe the same account.
    from app.routers import earning_accounts as routes

    assert await database.get_latest_balance("node") == 2.1
    ids = [row["id"] for row in (await routes.accounts({}))["accounts"]]
    selection = routes.Selection(ids=ids, scope="history")
    proposal = await routes.preview(selection, {})
    await routes.apply(routes.Approval(ids=ids, scope="history", token=proposal["token"], approve=True), {})
    history = await database.get_balance_history("node")
    assert payouts.daily_rate(history) == pytest.approx(1)
    assert (await database.get_earnings_summary())[0]["balance"] == 2
    assert (await database.get_earnings_dashboard_summary())["total"] == 2
    assert (await database.get_earnings_per_service())[0]["prev_balance"] == 1
    assert await database.get_latest_balance("node") == 2
