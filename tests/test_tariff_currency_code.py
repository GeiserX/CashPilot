"""N02: the tariff currency is a code CashPilotClub can convert, or it is refused.

Fleet saved "€" as the tariff currency. The exchange lookup takes codes only,
so every machine's electricity read as unknown ("Costs are known for 0 of 1
machine") after a save that said it worked. The two unambiguous symbols now
mean their code (€ EUR, £ GBP) when saved and when read, so a tariff already
stored as "€" works too. Anything else must be a three-letter code; once the
rates are loaded, a code they do not price is refused at save time. Before
they load, the code is checked against the list Frankfurter prices, so an
offline save of a real code works and "ABC" is still refused.
"""

from __future__ import annotations

from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import main
from app.main import app

RATES = {"USD": 1.0, "EUR": 0.92, "GBP": 0.79}


@pytest.fixture
def client(monkeypatch):
    async def _no_lifespan(a):
        yield

    from contextlib import asynccontextmanager

    monkeypatch.setattr(app.router, "lifespan_context", asynccontextmanager(_no_lifespan))
    with TestClient(app, raise_server_exceptions=False) as c:
        yield c


def _post(client, data, rates=RATES):
    with (
        patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "owner", "r": "owner"}),
        patch.dict(main.exchange_rates._fiat_rates, rates, clear=True),
        patch("app.main.database.set_config_bulk", new_callable=AsyncMock) as save,
        patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        patch("app.main.catalog.get_service", return_value=None),
    ):
        resp = client.post("/api/config", json={"data": data})
    return resp, save


@pytest.mark.parametrize(("typed", "code"), [("€", "EUR"), (" £ ", "GBP"), ("eur", "EUR"), ("GBP", "GBP")])
def test_a_symbol_or_code_is_saved_as_the_code(client, typed, code):
    resp, save = _post(client, {"power_price_per_kwh": "0.32", "power_currency": typed})
    assert resp.status_code == 200
    assert save.call_args.args[0]["power_currency"] == code


@pytest.mark.parametrize("typed", ["$", "euro", "E1R", "XYZ"])
def test_anything_the_rates_cannot_convert_is_refused(client, typed):
    resp, save = _post(client, {"power_price_per_kwh": "0.32", "power_currency": typed})
    assert resp.status_code == 400
    assert "three-letter code" in resp.json()["detail"]
    save.assert_not_called()


def test_before_the_rates_load_a_well_formed_code_is_kept(client):
    resp, save = _post(client, {"power_price_per_kwh": "0.32", "power_currency": "CHF"}, rates={"USD": 1.0})
    assert resp.status_code == 200
    assert save.call_args.args[0]["power_currency"] == "CHF"


@pytest.mark.parametrize("typed", ["ABC", "XYZ", "QQQ", "BGN"])
def test_before_the_rates_load_an_unknown_code_is_refused(client, typed):
    """N02 review: with only USD cached, "ABC" was saved with HTTP 200."""
    resp, save = _post(client, {"power_price_per_kwh": "0.32", "power_currency": typed}, rates={"USD": 1.0})
    assert resp.status_code == 400
    assert "three-letter code" in resp.json()["detail"]
    save.assert_not_called()


@pytest.mark.parametrize("typed", ["EUR", "gbp", "€", "JPY", "PLN"])
def test_before_the_rates_load_a_supported_code_is_saved(client, typed):
    resp, save = _post(client, {"power_price_per_kwh": "0.32", "power_currency": typed}, rates={"USD": 1.0})
    assert resp.status_code == 200
    assert save.call_args.args[0]["power_currency"] == {"€": "EUR"}.get(typed, typed.upper())


def test_an_empty_currency_is_still_allowed(client):
    resp, save = _post(client, {"power_price_per_kwh": "0.32", "power_currency": ""})
    assert resp.status_code == 200


@pytest.mark.asyncio
async def test_a_tariff_already_stored_as_a_symbol_is_read_as_its_code():
    config = {"power_price_per_kwh": "0.30", "power_currency": "€"}
    with (
        patch.dict(main.exchange_rates._fiat_rates, RATES, clear=True),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earned_by_platform", AsyncMock(return_value={"honeygain": 10.0})),
        patch.object(main.database, "get_config", AsyncMock(return_value=config)),
        patch.object(main, "_require_auth_api", lambda _r: None),
    ):
        result = await main.api_earnings_net(request=None, days=7)
    assert result.get("fx_unavailable") is not True
    assert result["cost_known"] is True
