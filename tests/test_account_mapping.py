"""Owner decisions, never equal balances, determine whether streams overlap."""

from datetime import UTC, datetime, timedelta
from uuid import uuid4

import pytest
import pytest_asyncio

from app import database
from app.routers import earning_accounts as routes

pytestmark = pytest.mark.asyncio


@pytest_asyncio.fixture
async def ledger(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    await database.init_db()
    yield
    await database.close_shared()


async def seed():
    for source in ("server", "desktop"):
        account = str(uuid4())
        await database.upsert_earnings_many(
            [
                dict(
                    platform="grass",
                    source=source,
                    account_id=account,
                    balance=balance,
                    date=(datetime.now(UTC).date() - timedelta(days=12 - balance)).isoformat(),
                )
                for balance in (10, 11, 12)
            ]
        )


async def group(scope="history"):
    ids = [r["id"] for r in (await routes.accounts({}))["accounts"]]
    body = routes.Selection(ids=ids, scope=scope)
    preview = await routes.preview(body, {})
    approval = routes.Approval(**body.model_dump(), token=preview["token"], approve=True)
    await routes.apply(approval, {})
    return preview, approval


async def test_same_account_counts_once(ledger):
    await seed()
    preview, _ = await group()
    assert preview["before"]["accrued_usd"] == 4
    assert preview["before"]["balances"] == {"USD": 24}
    assert preview["after"]["accrued_usd"] == 2
    assert preview["after"]["balances"] == {"USD": 12}
    assert (await database.get_earned_by_platform())["grass"] == 2
    assert (await database.get_earnings_dashboard_summary())["total"] == 12


async def test_distinct_accounts_add(ledger):
    await seed()
    assert (await database.get_earned_by_platform())["grass"] == 4
    assert (await database.get_earnings_dashboard_summary())["total"] == 24


async def test_same_uuid_on_two_sources_is_not_a_mapping_and_retry_is_an_update(ledger):
    shared, other = str(uuid4()), str(uuid4())
    rows = [
        dict(platform="grass", source=source, account_id=account_id, balance=10)
        for source, account_id in (("a", shared), ("a", other), ("b", shared))
    ]
    for _ in range(2):
        assert await database.upsert_earnings_many(rows) == 3
    await database.upsert_earnings_many([{**rows[0], "balance": 11}])
    await database.init_db()
    assert len((await routes.accounts({}))["accounts"]) == 3
    assert await database.get_latest_balance("grass") == 31


async def test_settlement_overlap_and_monthly_export(ledger):
    from unittest.mock import AsyncMock

    from app import income_export, payouts

    server, desktop = str(uuid4()), str(uuid4())
    for day, amount in enumerate((9, 10, 1, 2), 1):
        if day > 1:
            await database.upsert_earnings("grass", amount, date=f"2026-01-0{day}", earned=day, account_id=server)
        if day < 4:
            await database.upsert_earnings_many(
                [
                    dict(
                        platform="grass",
                        balance=amount + (0.1 if day > 1 else 0),
                        source="desktop",
                        account_id=desktop,
                        date=f"2026-01-0{day}",
                    )
                ]
            )
    preview, _ = await group()
    assert preview["after"]["accrued_usd"] == 3
    history = await database.get_balance_history("grass", days=3650)
    assert [r["balance"] for r in history] == [9, 10, 1, 2]
    assert payouts.daily_rate(history) == 1
    assert (await database.get_earnings_per_service())[0]["prev_balance"] == 1
    assert [r["balance"] for r in await database.get_earnings_history("all")] == [2, 1, 10, 9]
    assert [step.amount async for step in database.iter_earned_steps()] == [1, 1, 1]
    rows = [
        row
        async for row in income_export.iter_koinly_rows(
            "2026-01-01", "2026-01-31", "USD", AsyncMock(return_value={}), "accrual"
        )
    ]
    assert len(rows) == 1 and rows[0][3] == "3"


async def test_future_keeps_first_mapped_gain_and_past_export(ledger):
    await seed()
    preview, _ = await group("future")
    assert preview["changes"] == []
    assert preview["before"] == preview["after"]
    assert (await database.get_earned_by_platform())["grass"] == 4
    for r in (await routes.accounts({}))["accounts"]:
        assert r["canonical_id"] is None and r["pending_canonical_id"]
        await database.upsert_earnings(
            "grass",
            13,
            date=preview["effective_date"],
            account_id=r["account_id"],
            source="server" if r["source"] == "Server" else "desktop",
        )
    assert (await database.get_earned_by_platform())["grass"] == 5
    assert sum([s.amount async for s in database.iter_earned_steps()]) == 5


async def test_history_approval_is_read_only_until_applied_and_one_shot(ledger):
    from fastapi import HTTPException

    await seed()
    ids = [r["id"] for r in (await routes.accounts({}))["accounts"]]
    body = routes.Selection(ids=ids, scope="history")
    preview = await routes.preview(body, {"uid": 1})
    assert len(preview["changes"]) == 3
    assert (await database.get_earnings_dashboard_summary())["total"] == 24
    approval = routes.Approval(**body.model_dump(), token=preview["token"], approve=True)
    for change, uid in (({"scope": "future"}, 1), ({}, 2), ({"ids": ids[:1]}, 1), ({"approve": False}, 1)):
        with pytest.raises(HTTPException):
            await routes.apply(approval.model_copy(update=change), {"uid": uid})
    await database.upsert_earnings("grass", 99, source="third")
    with pytest.raises(HTTPException) as exc:
        await routes.apply(approval, {"uid": 1})
    assert exc.value.status_code == 409
    _, fresh = await group()
    with pytest.raises(HTTPException) as exc:
        await routes.apply(fresh, {})
    assert exc.value.status_code == 409
    db = await database._get_db()
    assert (await (await db.execute("SELECT COUNT(*) FROM earnings")).fetchone())[0] == 7


async def test_unpriced_gap_currency_change_and_partial_overlap(ledger):
    for source in ("server", "desktop"):
        account_id = str(uuid4())
        for day, (currency, rate) in enumerate([("USD", 1), ("XMR", 10), ("XMR", None), ("XMR", 12), ("XMR", 13)]):
            await database.upsert_earnings(
                "pool",
                day + 1,
                currency,
                date=(datetime.now(UTC).date() - timedelta(days=4 - day)).isoformat(),
                source=source,
                account_id=account_id,
                fx_rate_usd=rate,
            )
    preview, _ = await group()
    assert preview["after"]["accrued_usd"] == 13
    assert preview["after"]["unpriced"] == ["pool"]
    assert preview["after"]["balances"] == {"XMR": 5}
    assert (await database.get_earnings_dashboard_summary())["today"] == 13
    assert (await database.get_daily_earnings(1))[0]["amount"] == 13
    assert (await database.get_earned_by_platform())["pool"] == 13
    assert sum([step.amount async for step in database.iter_earned_steps()]) == 3


async def test_collector_rotates_and_discards_inflight_result(ledger):
    key = "honeygain_email"
    await database.set_config(key, "first")
    initial = await database.collector_account("honeygain", key, "first")
    assert initial
    await database.upsert_earnings("honeygain", 10, account_id=initial, collector=True)
    await database.set_config(key, "first")
    assert await database.collector_account("honeygain", key, "first") == initial
    await database.set_config(key, "second")
    assert await database.collector_account("honeygain", key, "first") is None
    changed = await database.collector_account("honeygain", key, "second")
    assert changed and changed != initial
    await database.upsert_earnings("honeygain", 90, account_id=initial, collector=True)
    assert await database.get_latest_balance("honeygain", account_id=changed) is None
    await database.upsert_earnings("honeygain", 50, account_id=changed, collector=True)
    assert await database.get_latest_balance("honeygain") == 50
    assert sorted(r["balance"] for r in (await routes.accounts({}))["accounts"]) == [10, 50]
    assert (await database.get_earned_by_platform())["honeygain"] == 0


async def test_worker_components_do_not_replace_the_account_or_each_other(ledger, monkeypatch, tmp_path):
    from unittest.mock import AsyncMock

    from app import main, worker_api

    monkeypatch.setattr(worker_api, "_WORKER_ID_FILE", tmp_path / ".worker_id")
    nodes = [dict(slug="mysterium", instance=i, node=f"node{i}", balance=i, lifetime=10) for i in (1, 2)]
    worker_api._node_accounts(nodes)
    ids = [r["account_id"] for r in nodes]
    worker_api._node_accounts(nodes)
    assert ids == [r["account_id"] for r in nodes] and ids[0] != ids[1]
    nodes[1].update(account_id=ids[0], worker_id=999)
    monkeypatch.setattr(
        main.placement,
        "runs_on",
        lambda _: {"mysterium": [dict(worker_id=3, online=True, android=False, status="running")]},
    )
    monkeypatch.setattr(main, "_proxy_to_worker", AsyncMock(return_value={"nodes": nodes}))
    rows = await main._read_node_figures("mysterium")
    assert [r["worker_id"] for r in rows] == [3, 3]
    totals = await database.record_node_figures("mysterium", rows, "MYST")
    assert totals["balance"] == 3
    assert (await routes.accounts({}))["accounts"] == []


async def test_worker_and_owner_http_contract(ledger, monkeypatch):
    from unittest.mock import AsyncMock

    import httpx

    from app import auth, main

    monkeypatch.setattr(main, "_authenticate_worker_heartbeat", AsyncMock(return_value="ok"))
    root = "/api/earnings/accounts"
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=main.app), base_url="http://test") as client:
        assert (await client.get(root)).status_code == 401
        client.cookies.set(auth.SESSION_COOKIE, auth.create_session_token(2, "reader", "reader"))
        assert (await client.post(root + "/preview", json={})).status_code == 403
        client.cookies.clear()
        row = dict(
            slug="grass", balance=12, date=datetime.now(UTC).date().isoformat(), source="server", canonical_id="ignored"
        )

        async def send(cid, uid):
            return await client.post(
                "/api/workers/earnings-import", json=dict(client_id=cid, readings=[dict(row, account_id=uid)])
            )

        uid = str(uuid4())
        for invalid in ("login@example.org", uid.upper(), uid[:14] + "1" + uid[15:], ""):
            assert (await send("desktop", invalid)).status_code == 422
        assert (await send("server", uid)).status_code == 403
        for cid in ("first", "second", "first"):
            response = await send(cid, uid)
            assert response.status_code == 200 and response.json()["imported"] == 1
        client.cookies.set(auth.SESSION_COOKIE, auth.create_session_token(1, "owner", "owner"))
        accounts = (await client.get(root)).json()["accounts"]
        assert len(accounts) == 2 and all(r["canonical_id"] is None for r in accounts)
        body = dict(ids=[r["id"] for r in accounts], scope="history")
        proposal = (await client.post(root + "/preview", json=body)).json()
        assert proposal["before"]["balances"] == {"USD": 24}
        approval = dict(body, token=proposal["token"], approve=True)
        assert (await client.post(root + "/apply", json=approval)).status_code == 200
        assert (await client.post(root + "/apply", json=approval)).status_code == 409
        assert await database.get_latest_balance("grass") == 12


async def test_missing_server_day_keeps_counter_anchor_across_settlement(ledger):
    server, client = str(uuid4()), str(uuid4())
    await database.upsert_earnings("node", 10, earned=10, date="2026-01-01", account_id=server)
    await database.upsert_earnings("node", 11, date="2026-01-02", source="mac", account_id=client)
    await database.upsert_earnings("node", 1, earned=12, date="2026-01-03", account_id=server)
    preview, _ = await group()
    assert preview["after"]["accrued_usd"] == 2
    assert [step.amount async for step in database.iter_earned_steps()] == [1, 1]


async def test_split_is_independent_of_same_day_order(ledger):
    await seed()
    await group()
    accounts = (await routes.accounts({}))["accounts"]
    body = routes.Selection(ids=[accounts[0]["id"]], scope="future")
    proposal = await routes.preview(body, {})
    await routes.apply(routes.Approval(**body.model_dump(), approve=True, token=proposal["token"]), {})
    for row in accounts:
        await database.upsert_earnings(
            "grass",
            13,
            date=proposal["effective_date"],
            account_id=row["account_id"],
            source="server" if row["source"] == "Server" else "desktop",
        )
    assert sum([s.amount async for s in database.iter_earned_steps()]) == 4
    assert (await database.get_earned_by_platform())["grass"] == 4


async def test_cross_provider_and_partial_application_are_rejected(ledger):
    import sqlite3

    from fastapi import HTTPException

    await seed()
    ids = [r["id"] for r in (await routes.accounts({}))["accounts"]]
    await database.upsert_earnings("other", 5)
    with pytest.raises(HTTPException):
        await group()
    body = routes.Selection(ids=ids, scope="history")
    proposal = await routes.preview(body, {})
    with sqlite3.connect(database.DB_PATH) as conn:
        conn.execute("""CREATE TRIGGER fail_second BEFORE INSERT ON account_rules
                        WHEN EXISTS(SELECT 1 FROM account_rules)
                        BEGIN SELECT RAISE(ABORT,'second rule'); END""")
    with pytest.raises(sqlite3.IntegrityError):
        await routes.apply(routes.Approval(**body.model_dump(), approve=True, token=proposal["token"]), {})
    assert all(not r["canonical_id"] for r in (await routes.accounts({}))["accounts"])


async def test_legacy_history_can_be_linked_without_rewriting_rows(ledger):
    for source in ("server", "mac"):
        for i in range(3):
            await database.upsert_earnings("grass", 10 + i, source=source, date=f"2026-01-0{i + 1}")
    await database.init_db()
    assert all(r["account_id"] is None for r in (await routes.accounts({}))["accounts"])
    preview, _ = await group()
    assert preview["before"]["accrued_usd"] == 4 and preview["after"]["accrued_usd"] == 2
    assert sum([s.amount async for s in database.iter_earned_steps()]) == 2


async def test_saving_the_same_token_keeps_the_stream(ledger):
    key = "grass_access_token"
    first = str(uuid4())
    await database.set_config(key, first)
    initial = await database.collector_account("grass", key, first)
    assert initial and initial != first
    await database.set_config_bulk({key: first})
    assert await database.collector_account("grass", key, first) == initial
    second = str(uuid4())
    await database.set_config(key, second)
    assert await database.collector_account("grass", key, second) != initial


async def test_default_endpoint_uses_the_catalog_to_register_a_stream(ledger, monkeypatch):
    from app import catalog
    from app.collectors import account_setting

    key = account_setting("storj", {})
    assert key == "storj_api_url"
    initial = await database.collector_account("storj", key, "")
    assert initial and await database.collector_account("storj", key, "") == initial
    await database.set_config(key, "http://node.example:14002")
    assert await database.collector_account("storj", key, "http://node.example:14002") != initial

    # Changing only the catalog declaration changes which defaults are eligible.
    monkeypatch.setattr(catalog, "get_service", lambda slug: {"collector": {}})
    assert account_setting("storj", {}) is None
    assert account_setting("storj", {key: "http://node.example:14002"}) == key


def _day(offset):
    return (datetime.now(UTC).date() + timedelta(days=offset)).isoformat()


async def _age_through(day):
    async with await database._get_db() as db:
        await db.execute("UPDATE earnings SET created_at=datetime('now','-900 days') WHERE date<=?", (day,))
        await db.commit()


async def _split_yesterday(account):
    # Advance the approved rule's effective day without changing the machine clock.
    row = next(a for a in (await routes.accounts({}))["accounts"] if a["account_id"] == account)
    body = routes.Selection(ids=[row["id"]], scope="future")
    preview = await routes.preview(body, {})
    await routes.apply(routes.Approval(**body.model_dump(), approve=True, token=preview["token"]), {})
    async with await database._get_db() as db:
        await db.execute(
            "UPDATE account_rules SET effective=? WHERE effective=?", (_day(-1), preview["effective_date"])
        )
        await db.commit()
    return body


@pytest.mark.parametrize("purge", [False, True])
async def test_late_split_uses_the_last_group_winner_before_the_boundary(ledger, purge):
    from unittest.mock import AsyncMock

    from app import income_export

    a, b = str(uuid4()), str(uuid4())
    await database.upsert_earnings("pool", 10, date=_day(-2), account_id=a)
    await database.upsert_earnings("pool", 9, date=_day(-2), account_id=b, source="desktop")
    await group()
    body = await _split_yesterday(b)
    await database.upsert_earnings("pool", 30, date=_day(-1), account_id=a)
    await database.upsert_earnings("pool", 12, date=_day(0), account_id=b, source="desktop")
    if purge:
        await _age_through(_day(-2))
        await database.purge_old_data()
    steps = [s async for s in database.iter_earned_steps()]
    assert [(s.since, s.amount) for s in steps] == [(_day(-2), 20), (_day(-2), 2)]
    assert await database.get_earned_by_platform() == {"pool": 22}
    assert (await database.get_earnings_dashboard_summary())["today"] == 2
    preview = await routes.preview(body, {})
    assert preview["before"]["accrued_native"] == {"USD": 22}
    assert preview["after"]["accrued_usd"] == 22
    assert (await database.get_earnings_per_service())[0]["delta"] == 22
    monthly = [
        row
        async for row in income_export.iter_koinly_rows(_day(-2), _day(0), "USD", AsyncMock(return_value={}), "accrual")
    ]
    assert sum(float(row[3]) for row in monthly) == 22


async def test_retention_keeps_logical_predecessor_when_observer_changes(ledger):
    await database.upsert_earnings("pool", 10, date=_day(-1), account_id=str(uuid4()))
    await database.upsert_earnings("pool", 12, source="desktop", date=_day(0), account_id=str(uuid4()))
    await group()
    await database.upsert_earnings("inactive", 50, date=_day(-1))
    await _age_through(_day(-1))
    assert await database.get_earned_by_platform() == {"pool": 2, "inactive": 0}
    await database.purge_old_data()
    assert await database.get_earned_by_platform() == {"pool": 2}
    assert [s.amount async for s in database.iter_earned_steps()] == [2]


async def test_retention_keeps_split_anchor_even_if_old_group_has_a_newer_expired_row(ledger):
    a, b = str(uuid4()), str(uuid4())
    await database.upsert_earnings("pool", 10, date=_day(-2), account_id=a)
    await database.upsert_earnings("pool", 9, date=_day(-2), source="desktop", account_id=b)
    await group()
    await _split_yesterday(b)
    await database.upsert_earnings("pool", 30, date=_day(-1), account_id=a)
    await database.upsert_earnings("pool", 31, date=_day(0), account_id=a)
    await database.upsert_earnings("pool", 12, date=_day(0), source="desktop", account_id=b)
    await _age_through(_day(-1))
    await database.purge_old_data()
    steps = [s async for s in database.iter_earned_steps() if s.date == _day(0)]
    assert sorted(s.amount for s in steps) == [1, 2]
    assert (await database.get_earnings_dashboard_summary())["today"] == 3


async def test_retired_winner_uses_previous_logical_balance_and_ignores_initial_holdings(ledger):
    key = "grass_access_token"
    await database.set_config(key, "first")
    server = await database.collector_account("grass", key, "first")
    desktop = str(uuid4())
    for day, amount in [(-1, 10), (0, 12)]:
        await database.upsert_earnings("grass", amount, date=_day(day), account_id=server)
        await database.upsert_earnings("grass", amount, date=_day(day), account_id=desktop, source="desktop")
    await group()
    await database.set_config(key, "second")
    await database.upsert_earnings("grass", 90, account_id=str(uuid4()), source="other")
    (row,) = await database.get_earnings_per_service()
    assert row["balance"] == 102
    assert row["prev_balance"] == 10
    assert row["delta"] == 2


async def test_legacy_last_id_wins_until_owner_chooses_server_priority(ledger):
    await database.upsert_earnings("pool", 10, earned=20)
    await database.upsert_earnings("pool", 12, source="desktop")
    assert await database.get_latest_balance("pool") == 12
    assert (await database.get_balance_history("pool"))[0]["balance"] == 12
    proposal, _ = await group()
    assert proposal["before"]["balances"] == {"USD": 12}
    assert proposal["after"]["balances"] == {"USD": 10}
    assert await database.get_latest_balance("pool") == 10


async def test_tagged_cutover_compares_dates_within_the_same_source(ledger):
    await database.upsert_earnings("pool", 10, date=_day(-1))
    await database.upsert_earnings("pool", 20, date=_day(-1), account_id=str(uuid4()))
    await database.upsert_earnings("pool", 2, date=_day(-1), source="desktop")
    assert await database.get_latest_balance("pool") == 22
    await database.upsert_earnings("pool", 3)
    assert await database.get_latest_balance("pool") == 23


async def test_tariff_clear_preserves_only_an_unchanged_active_token(ledger):
    key = "grass_access_token"
    await database.set_config_bulk({key: "first", "power_price_per_kwh": "0.3"})
    account = await database.collector_account("grass", key, "first")
    data = {key: "first", "power_price_per_kwh": "", "electricity_price_per_kwh": ""}
    await database.set_tariff_config(data, {"price": "0.3", "currency": ""})
    assert await database.collector_account("grass", key, "first") == account
    await database.set_tariff_config({**data, key: "second"})
    assert await database.collector_account("grass", key, "second") != account


async def test_preview_points_are_unpriced_by_design(ledger):
    await database.upsert_earnings("grass", 10, "GRASS")
    preview, _ = await group()
    assert preview["before"]["unpriced"] == preview["after"]["unpriced"] == []


async def test_partial_price_bonus_reaches_balance_and_lifetime(ledger, monkeypatch):
    from unittest.mock import AsyncMock

    from app import exchange_rates, main

    monkeypatch.setattr(main, "_require_reader", lambda request: None)
    monkeypatch.setattr(main, "_get_all_worker_containers", AsyncMock(return_value=[]))
    monkeypatch.setattr(exchange_rates, "to_usd", lambda *args: None)
    await database.set_config("pool_signup_bonus", "4")
    for rate in (0.1, None):
        await database.upsert_earnings("pool", 10, "MYST", fx_rate_usd=rate, account_id=str(uuid4()))
    summary = await main.api_earnings_summary(None)
    assert summary["total"] == 1
    assert summary["total_bonus"] == 0.2
    assert summary["total_adjusted"] == summary["earned_all_time"] == 0.8


async def test_stale_write_is_distinct_from_an_unchanged_valid_sample(ledger):
    key = "grass_access_token"
    await database.set_config(key, "a")
    account = await database.collector_account("grass", key, "a")

    async def write():
        return await database.upsert_earnings("grass", 10, fx_rate_usd=1, account_id=account, collector=True)

    assert await write() is True
    assert await write() is True
    await database.set_config(key, "b")
    assert await write() is False


async def test_stale_collector_cannot_clear_alerts_or_record_a_recovery(ledger, monkeypatch):
    from unittest.mock import AsyncMock, Mock

    from app import collectors, main
    from app.collectors.base import EarningsResult
    from app.collectors.bytelixir import BytelixirCollector

    key = "bytelixir_session_cookie"
    await database.set_config(key, "first")
    collector = BytelixirCollector(session_cookie="first")
    alert = {"platform": "bytelixir", "kind": "collector", "error": "old failure"}
    monkeypatch.setattr(main, "_collector_alerts", [alert])
    monkeypatch.setattr(main, "_collected_ok_last_run", set())
    monkeypatch.setattr(database, "get_deployments", AsyncMock(return_value=[{"slug": "bytelixir"}]))
    monkeypatch.setattr(collectors, "make_collectors", lambda *_: [collector])
    monkeypatch.setattr(collectors, "_close_stale", AsyncMock())
    monkeypatch.setattr(main, "_get_all_worker_containers", AsyncMock(return_value=[]))
    monkeypatch.setattr(main, "_flatline_check", AsyncMock(return_value=[]))
    monkeypatch.setattr(main, "_record_balance_reads", reads := AsyncMock())
    monkeypatch.setattr(main.metrics, "record_collection_end", end := Mock())
    monkeypatch.setattr(main, "_detect_payout", detect := AsyncMock())
    monkeypatch.setattr(database, "clear_alerts", clear := AsyncMock())
    monkeypatch.setattr(main, "_spawn", lambda coro: coro.close())

    async def rotate(active):
        assert active.account_id == await database.collector_account("bytelixir", key, "first")
        await database.set_config(key, "second")
        return EarningsResult(platform="bytelixir", balance=5)

    monkeypatch.setattr(main, "_collect_bounded", rotate)
    await main._run_collection()
    assert await database.get_earnings_summary() == []
    reads.assert_awaited_once_with({})
    assert "bytelixir" not in main._collected_ok_last_run
    assert alert in main._collector_alerts
    clear.assert_not_awaited()
    detect.assert_not_awaited()
    assert end.call_args.args[1:] == (False, 0, 1)


async def test_bytelixir_fallback_uses_only_the_current_collector(ledger, monkeypatch):
    from unittest.mock import AsyncMock

    import httpx

    from app.collectors.bytelixir import BytelixirCollector

    collector = BytelixirCollector(session_cookie="first")
    account = str(uuid4())
    collector.account_id = account
    await database.upsert_earnings("bytelixir", 10, account_id=account)
    await database.upsert_earnings("bytelixir", 9, account_id=str(uuid4()), source="desktop")
    request = httpx.Request("GET", "https://example.invalid/en")
    client = AsyncMock()
    client.get.side_effect = [
        httpx.Response(200, text="<p>missing</p>", request=request),
        httpx.Response(200, json={"data": {"balance": "12"}}, request=request),
    ]
    monkeypatch.setattr(collector, "_get_client", lambda: client)
    result = await collector.collect()
    assert await database.get_latest_balance("bytelixir") == 19
    assert result.balance == 12 and result.warning and result.error is None


async def test_progress_uses_individual_balance_in_browser(ledger, monkeypatch):
    import json
    import subprocess
    from pathlib import Path
    from unittest.mock import AsyncMock

    from app import main

    for _ in range(2):
        await database.upsert_earnings("sample", 6, account_id=str(uuid4()))
    service = {"name": "Sample", "slug": "sample", "cashout": {"min_amount": 10, "currency": "USD"}}
    monkeypatch.setattr(main, "_require_auth_api", lambda request: None)
    monkeypatch.setattr(main.catalog, "get_service", lambda _: service)
    monkeypatch.setattr(main, "_node_totals", AsyncMock(return_value={}))
    monkeypatch.setattr(main, "_require_reader", lambda request: None)
    (row,) = await main.api_earnings_breakdown(None)
    assert row["delta"] == 0
    assert row["balance"] == 12 and row["cashout"]["projection_balance"] == 6
    assert row["cashout"]["eligible"] is False
    data = await main.api_payout_progress(None, "sample")
    assert data["current_balance"] == 12
    assert data["projection"]["remaining"] == 4
    js = (Path(__file__).parents[1] / "app/static/js/app.js").read_text()
    render = js[js.index("async function loadPayoutProgress()") : js.index("function wirePayoutForm(")]
    harness = """
    const data = JSON.parse(process.argv[1]);
    const card={dataset:{slug:"sample"},style:{}}, body={}, _canWrite=false;
    const document={getElementById: id => id.endsWith('card')?card:body};
    const api=async path=>path.includes('payout-progress')?data:{confirmed:[]};
    const escapeHtml=String, formatAmount=String, wirePayoutForm=()=>{};
    const t=(key,args)=>args?.min || key;
    """
    result = subprocess.run(
        [
            "node",
            "-e",
            harness + render + "loadPayoutProgress().then(()=>console.log(body.innerHTML))",
            json.dumps(data),
        ],
        check=True,
        text=True,
        capture_output=True,
    )
    assert "width:60.0%" in result.stdout and 'aria-label="10"' in result.stdout
    assert "12 USD" in result.stdout


async def test_legacy_current_query_does_not_rescan_every_day_for_tags(ledger):
    """Measure SQLite instructions, independent of the speed of the test machine."""
    import sqlite3

    with sqlite3.connect(database.DB_PATH) as db:

        def cost(first, end):
            db.executemany(
                """INSERT INTO earnings(platform,source,date,balance)
                   VALUES('pool','server',date('2000-01-01',?),?)""",
                ((f"+{n} days", n) for n in range(first, end)),
            )
            ticks = 0

            def tick():
                nonlocal ticks
                ticks += 1
                return 0

            db.set_progress_handler(tick, 1000)
            (row,) = db.execute(database._LATEST_BALANCES).fetchall()
            db.set_progress_handler(None, 0)
            assert row[1] == end - 1
            return ticks

        small = cost(0, 2000)
        large = cost(2000, 8000)
        assert 0 < large < 6 * small


async def test_split_freezes_missing_price_and_currency_at_the_boundary(ledger):
    a, b = str(uuid4()), str(uuid4())
    await database.upsert_earnings("pool", 10, "XMR", date=_day(-2), account_id=a)
    await database.upsert_earnings("pool", 10, "XMR", date=_day(-2), account_id=b, source="desktop", fx_rate_usd=1)
    await group()
    body = await _split_yesterday(b)
    await database.upsert_earnings("pool", 30, "USD", date=_day(-1), account_id=a)
    await database.upsert_earnings("pool", 12, "XMR", date=_day(0), account_id=b, source="desktop", fx_rate_usd=1)
    assert await database.get_earned_by_platform() == {"pool": 0}
    assert [s.amount async for s in database.iter_earned_steps()] == [2]
    proposal = await routes.preview(body, {})
    assert proposal["before"] == proposal["after"]
    assert proposal["before"]["accrued_native"] == {"XMR": 2}
    assert proposal["before"]["accrued_usd"] == 0
    assert proposal["before"]["unpriced"] == ["pool"]
    assert {r["currency"]: r["delta"] for r in await database.get_earnings_per_service()} == {"XMR": 2, "USD": 0}
