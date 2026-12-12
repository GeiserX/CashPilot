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
