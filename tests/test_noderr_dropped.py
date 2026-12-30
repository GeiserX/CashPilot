"""Noderr is dropped: nobody is offered it, and an install that has it loses nothing.

CashPilotClub never ran Noderr, so the only traces an install can have are a phone
that reports the app, a tracking record, readings and payouts.
"""

from __future__ import annotations

import asyncio
import json
from datetime import UTC, datetime
from unittest.mock import patch

import pytest
import yaml
from fastapi.testclient import TestClient

from app import catalog, compose_generator, database, main
from tests.test_main_routes import _auth_owner


@pytest.fixture
def client(tmp_path):
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
        _auth_owner(),
    ):
        asyncio.run(_seed())
        yield TestClient(main.app)
        asyncio.run(database.close_shared())


async def _seed():
    await database.init_db()
    await database.upsert_worker(
        "cid-phone",
        name="phone",
        apps=json.dumps([{"slug": "noderr", "running": True}]),
        system_info=json.dumps({"os": "Android", "device_type": "android"}),
    )
    await database.save_deployment(slug="noderr", container_id="", status="external")
    await database.upsert_earnings("noderr", 1.5, "USD", date=datetime.now(UTC).strftime("%Y-%m-%d"))


def _json(client, path):
    response = client.get(path)
    assert response.status_code == 200, f"{path}: {response.text}"
    return response.json()


def test_nobody_is_offered_noderr(client):
    offered = {s["slug"] for s in _json(client, "/api/services/available")}
    assert "honeygain" in offered
    assert "noderr" not in offered
    assert client.post("/api/deploy/noderr", json={"env": {}}).status_code == 410
    assert "noderr" not in yaml.safe_dump(compose_generator.generate_compose_all())


def test_no_view_of_noderr_links_to_it(client):
    """A link would send the reader to the download page the entry warns about."""
    assert "noderr.xyz" not in json.dumps(_json(client, "/api/services/noderr"))
    assert "noderr.xyz" not in json.dumps(_json(client, "/api/services/deployed"))
    assert catalog.get_service("noderr")["name"] == "Noderr Micronodes"


def test_an_install_with_noderr_keeps_its_row_and_history(client):
    row = next(r for r in _json(client, "/api/services/deployed") if r["slug"] == "noderr")
    assert (row["name"], row["container_status"], row["balance"]) == ("Noderr Micronodes", "running", 1.5)
    assert any(r["platform"] == "noderr" for r in _json(client, "/api/earnings"))


def test_the_tracking_record_can_be_removed_and_the_history_stays(client):
    asyncio.run(database.delete_worker(1))
    row = next(r for r in _json(client, "/api/services/deployed") if r["slug"] == "noderr")
    assert row["container_status"] == "external"
    response = client.request("DELETE", "/api/deployments/noderr")
    assert response.status_code == 200, response.text
    assert "noderr" not in {r["slug"] for r in _json(client, "/api/services/deployed")}
    assert any(r["platform"] == "noderr" for r in _json(client, "/api/earnings"))


def test_nodepay_is_dropped_too(client):
    """It now promotes games that you play with its coin."""
    assert "nodepay" not in {s["slug"] for s in _json(client, "/api/services/available")}
    assert client.post("/api/deploy/nodepay", json={"env": {}}).status_code == 410
    assert "nodepay.ai" not in json.dumps(_json(client, "/api/services/nodepay"))
    assert catalog.get_service("nodepay")["name"] == "Nodepay"
