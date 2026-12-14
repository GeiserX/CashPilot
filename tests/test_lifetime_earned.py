"""Cashing out must not make CashPilot forget what a service earned.

The dashboard total is the sum of current balances, so it fell by $37.54 the
morning EarnApp paid out. Confirmed payouts are the rest of the answer, and a
user needs to be able to record the ones detection never saw.
"""

from __future__ import annotations

import asyncio
from unittest.mock import AsyncMock, MagicMock, patch

import pytest
from fastapi import HTTPException

from app import database, main


@pytest.fixture
def db(tmp_path):
    with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"):
        asyncio.run(database.init_db())
        yield


def _add(**kw):
    with patch.object(main, "_require_writer", lambda request: {"r": "owner"}):
        return asyncio.run(main.api_add_payout(MagicMock(), main.ManualPayout(**kw)))


def test_a_recorded_cash_out_is_confirmed_and_counts(db):
    out = _add(platform="earnapp", amount=37.54, method="PayPal", date="2026-01-15")
    assert out["ok"] and out["currency"] == "USD"
    rows = asyncio.run(database.get_payouts("earnapp", confirmed_only=True))
    assert len(rows) == 1 and rows[0]["method"] == "PayPal" and rows[0]["detected_at"].startswith("2026-01-15")
    assert asyncio.run(database.get_confirmed_payout_totals()) == {"earnapp": 37.54}


@pytest.mark.parametrize("has_points", [False, True])
def test_grass_stage_2_manual_payout_uses_usdc(db, has_points):
    if has_points:
        asyncio.run(database.upsert_earnings("grass", 200.0, "GRASS"))
    assert _add(platform="grass", amount=5)["currency"] == "USDC"
    assert _add(platform="grass", amount=10, currency="GRASS")["currency"] == "GRASS"


def test_a_past_grass_payout_must_name_its_currency(db):
    """USDC is the current claim's unit; an earlier GRASS payout must not be stored as USDC."""
    with pytest.raises(HTTPException) as err:
        _add(platform="grass", amount=5, date="2026-01-15")
    assert err.value.status_code == 400
    assert asyncio.run(database.get_payouts("grass")) == []
    assert _add(platform="grass", amount=5, date="2026-01-15", currency="GRASS")["currency"] == "GRASS"
    today = main.datetime.now(main.UTC).date().isoformat()
    assert _add(platform="grass", amount=5, date=today)["currency"] == "USDC"


def test_grass_payout_progress_keeps_tokens_and_points_apart(db):
    asyncio.run(database.upsert_earnings("grass", 200.0, "GRASS"))
    _add(platform="grass", amount=5, currency="USDC")
    _add(platform="grass", amount=10, currency="GRASS")
    with (
        patch.object(main, "_require_auth_api"),
        patch.object(main, "_node_totals", AsyncMock(return_value={})),
    ):
        progress = asyncio.run(main.api_payout_progress(MagicMock(), "grass"))
    assert progress["current_balance"] == 200.0
    assert progress["record_currency"] == "USDC"
    assert progress["lifetime_earned"] is None
    assert progress["confirmed_payout_count"] == 2


def test_sentinel_payouts_use_the_new_ticker(db):
    asyncio.run(database.add_manual_payout("sentinel-dvpn", 12, "DVPN", None))
    asyncio.run(database.add_manual_payout("sentinel-dvpn", 6, "USD", 1.0))
    asyncio.run(database.add_manual_payout("earnapp", 9, "DVPN", None))
    asyncio.run(database.init_db())
    payouts = {p["amount"]: p["currency"] for p in asyncio.run(database.get_payouts())}
    assert payouts == {12: "DVPN", 6: "USD", 9: "DVPN"}
    with patch.object(main, "_require_auth_api"):
        displayed = asyncio.run(main.api_payouts(MagicMock(), "sentinel-dvpn"))
    assert {p["amount"]: p["currency"] for p in displayed["confirmed"]} == {12: "P2P", 6: "USD"}
    assert _add(platform="sentinel-dvpn", amount=5)["currency"] == "P2P"
    assert _add(platform="sentinel-dvpn", amount=7, currency="DVPN")["currency"] == "P2P"


def test_the_summary_adds_payouts_to_the_balance_total(db):
    asyncio.run(database.add_manual_payout("earnapp", 37.54, "USD", 1.0, "PayPal"))
    with (
        patch("app.main._require_reader", lambda request: None),
        patch.object(
            main.database,
            "get_earnings_dashboard_summary",
            AsyncMock(return_value={"total": 120.0, "today": 0, "month": 0, "today_change": 0, "month_change": None}),
        ),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
    ):
        s = asyncio.run(main.api_earnings_summary(MagicMock()))
    assert s["paid_out"] == 37.54
    assert s["earned_all_time"] == 157.54


def test_an_unknown_service_is_refused(db):
    with pytest.raises(HTTPException) as exc:
        _add(platform="no-such-service", amount=5)
    assert exc.value.status_code == 404


def test_a_future_date_or_a_non_positive_amount_is_refused():
    with pytest.raises(ValueError):
        main.ManualPayout(platform="earnapp", amount=5, date="2999-01-01")
    with pytest.raises(ValueError):
        main.ManualPayout(platform="earnapp", amount=0)


def test_a_mistaken_entry_can_be_removed(db):
    pid = asyncio.run(database.add_manual_payout("earnapp", 5.0))
    with patch.object(main, "_require_writer", lambda request: {"r": "owner"}):
        assert asyncio.run(main.api_delete_payout(MagicMock(), pid))["removed"]
        with pytest.raises(HTTPException):
            asyncio.run(main.api_delete_payout(MagicMock(), pid))
    assert asyncio.run(database.get_payouts("earnapp")) == []


def test_removing_never_touches_an_unanswered_question(db):
    pid = asyncio.run(database.record_probable_payout("honeygain", 25.65))
    assert not asyncio.run(database.delete_confirmed_payout(pid))
    assert len(asyncio.run(database.get_payouts("honeygain"))) == 1


def _summary(**patches):
    with (
        patch("app.main._require_reader", lambda request: None),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
    ):
        for target, value in patches.items():
            patch.object(main.database, target, value).start()
        try:
            return asyncio.run(main.api_earnings_summary(MagicMock()))
        finally:
            patch.stopall()


def test_promo_credit_the_balance_card_subtracts_is_not_counted_back(db):
    # Real rows, no mocked dashboard summary: $25 balance of which $5 is signup
    # bonus, so the card shows $20; a $10 cash-out makes $30 earned, not $35.
    asyncio.run(database.upsert_earnings("honeygain", 25.0, "USD"))
    asyncio.run(database.set_config("honeygain_signup_bonus", "5"))
    asyncio.run(database.add_manual_payout("honeygain", 10.0, "USD", 1.0, "PayPal", "2026-01-15"))
    s = _summary()
    assert s["total_adjusted"] == 20.0 and s["total_bonus"] == 5.0
    assert s["paid_out"] == 10.0
    assert s["earned_all_time"] == 30.0


def test_payouts_that_cannot_be_read_are_unknown_not_zero(db):
    asyncio.run(database.upsert_earnings("honeygain", 25.0, "USD"))
    s = _summary(get_confirmed_payout_totals=AsyncMock(side_effect=RuntimeError("database is locked")))
    assert s["paid_out"] is None and s["earned_all_time"] is None


def test_unpriced_payouts_reach_the_summary(db):
    asyncio.run(database.add_manual_payout("mysterium", 500.0, "MYST", None, "", "2026-01-15"))
    asyncio.run(database.add_manual_payout("honeygain", 10.0, "USD", 1.0))
    s = _summary()
    assert s["paid_out"] == 10.0 and s["unpriced_payouts"] == 1


def test_a_backdated_token_cash_out_is_not_priced_at_todays_rate(db):
    with patch.object(main.exchange_rates, "to_usd", lambda amount, currency: amount * 0.03):
        old = _add(platform="mysterium", amount=500, currency="MYST", date="2026-01-15")
        today = _add(platform="mysterium", amount=100, currency="MYST")
    assert old["priced"] is False and today["priced"] is True
    assert asyncio.run(database.get_confirmed_payout_totals()) == {"mysterium": pytest.approx(3.0)}
    assert asyncio.run(database.count_unpriced_confirmed_payouts()) == 1


def test_a_cash_out_cannot_be_recorded_while_a_detected_one_waits(db):
    # The bell prompt may be this same cash-out; recording it as well and then
    # confirming the prompt would count it twice.
    asyncio.run(database.record_probable_payout("earnapp", 37.54))
    with pytest.raises(HTTPException) as exc:
        _add(platform="earnapp", amount=37.54)
    assert exc.value.status_code == 409
    assert asyncio.run(database.get_payouts("earnapp", confirmed_only=True)) == []


def test_a_stablecoin_cash_out_counts_in_dollars(db):
    """Repocket pays in USDT and Proxybase XYZ in USDC. With no rate for them a
    cash-out recorded in either was stored unpriced and fell out of the totals."""
    from app import exchange_rates

    def response(body):
        r = MagicMock(status_code=200)
        r.json.return_value = body
        return r

    async def get(url, params=None):
        if "coingecko" in url:
            ids = (params or {}).get("ids", "").split(",")
            prices = {"tether": {"usd": 1.0}, "usd-coin": {"usd": 0.9998}}
            return response({i: prices[i] for i in ids if i in prices})
        return response({"rates": {}})

    client = AsyncMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)
    client.get = AsyncMock(side_effect=get)
    saved = (dict(exchange_rates._crypto_usd), exchange_rates._crypto_last_fetch, exchange_rates._fiat_last_fetch)
    try:
        with patch("app.exchange_rates.httpx.AsyncClient", return_value=client):
            asyncio.run(exchange_rates.refresh())
        usdt = _add(platform="repocket", amount=25.0, currency="USDT", method="Polygon")
        usdc = _add(platform="proxybase-xyz", amount=10.0, currency="USDC")
        assert usdt["priced"] and usdc["priced"]
        totals = asyncio.run(database.get_confirmed_payout_totals())
        assert totals["repocket"] == pytest.approx(25.0)
        assert totals["proxybase-xyz"] == pytest.approx(9.998)
    finally:
        exchange_rates._crypto_usd.clear()
        exchange_rates._crypto_usd.update(saved[0])
        exchange_rates._crypto_last_fetch, exchange_rates._fiat_last_fetch = saved[1], saved[2]


def test_claim_figures_share_the_exclusive_minimums_unit():
    """An exclusive minimum is shown unconverted, so the balance and the shortfall beside it are too."""
    from pathlib import Path

    src = (Path(__file__).resolve().parents[1] / "app/static/js/app.js").read_text(encoding="utf-8")
    assert "t('app.claim.balance_html', { amount: claimAmount(progressBalance) })" in src
    assert "t('app.claim.remaining', { amount: claimAmount(remaining) })" in src
    assert "co.min_amount_exclusive ? `&gt; ${claimAmount(minAmount)}`" in src
