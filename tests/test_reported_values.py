"""What a worker reports is stored in the form the pages expect."""

from __future__ import annotations

import asyncio
import json
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import database, main


@pytest.fixture
def client(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "t.db")
    asyncio.run(database.init_db())
    with patch("app.main._authenticate_worker_heartbeat", new_callable=AsyncMock, return_value="ok"):
        yield TestClient(main.app, raise_server_exceptions=False)


def _stored(client, entry, proxied=False):
    containers, info = ([], {"proxied": [entry]}) if proxied else ([entry], {})
    body = {"name": "box", "client_id": "box", "containers": containers, "system_info": info}
    # NaN is not JSON, but Python reads and writes it.
    response = client.post(
        "/api/workers/heartbeat", content=json.dumps(body), headers={"Content-Type": "application/json"}
    )
    assert response.status_code == 200, response.text
    worker = asyncio.run(database.list_workers())[0]
    if proxied:
        return json.loads(worker["system_info"])["proxied"][0]
    return json.loads(worker["containers"])[0]


@pytest.mark.parametrize("proxied", [False, True])
@pytest.mark.parametrize(
    ("field", "sent", "stored"),
    [
        ("status", "running", "running"),
        ("status", " Exited ", "exited"),
        ("status", "configured", "configured"),
        ("status", "", ""),
        ("status", None, None),
        ("status", "a&b", "unknown"),
        ("status", 7, "unknown"),
        ("tunnel_status", "a&b", "unknown"),
        ("cpu_percent", 1.5, 1.5),
        ("cpu_percent", "1.5", 1.5),
        ("cpu_percent", "a&b", None),
        ("cpu_percent", "nan", None),
        ("cpu_percent", float("nan"), None),
        ("memory_mb", [1], None),
        ("memory_mb", True, None),
        ("instance", 2, 2),
        ("instance", "2", 2),
        ("instance", "a&b", None),
    ],
)
def test_a_heartbeat_keeps_known_words_and_numbers(client, field, sent, stored, proxied):
    entry = _stored(client, {"slug": "storj", "name": "cashpilot-storj", field: sent}, proxied)
    assert entry[field] == stored
    assert type(entry[field]) is type(stored)


def test_a_missing_field_stays_missing(client):
    entry = {"slug": "storj", "name": "cashpilot-storj"}
    assert _stored(client, dict(entry)) == entry


def _import(client, readings):
    with patch("app.main.database.upsert_earnings_many", new_callable=AsyncMock, side_effect=len) as write:
        body = {"client_id": "box", "readings": [{"balance": 1.0, "date": "2026-01-01", **r} for r in readings]}
        response = client.post("/api/workers/earnings-import", json=body)
    assert response.status_code == 200, response.text
    return response.json(), write.await_args.args[0]


@pytest.mark.parametrize("currency", ["USD", "myst", " P2P ", "POINTS", "$GRASS", "USDC.e", "a-b_c", ""])
def test_an_import_keeps_a_currency_code(client, currency):
    answer, rows = _import(client, [{"slug": "storj", "currency": currency}])
    assert (answer["imported"], answer["skipped"]) == (1, [])
    assert rows[0]["currency"] == (currency.strip().upper() or "USD")


@pytest.mark.parametrize("currency", ["a&b", "US D", "-USD", "x" * 33])
def test_an_import_skips_a_service_with_another_text_as_currency(client, currency):
    answer, rows = _import(
        client,
        [
            {"slug": "storj", "currency": "USD", "date": "2026-01-02"},
            {"slug": "storj", "currency": currency},
            {"slug": "honeygain", "currency": "USD"},
        ],
    )
    assert (answer["imported"], answer["skipped"]) == (1, ["storj"])
    assert [row["platform"] for row in rows] == ["honeygain"]
