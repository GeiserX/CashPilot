"""A Mysterium node without a payout address answers with the all-zero address
(CashPilot-qrlg).

That burn address must be treated as no address ("Not set"), never displayed as
a configured wallet and never queried for an on-chain balance.
"""

from __future__ import annotations

import asyncio
import json
from unittest.mock import AsyncMock, patch

from app import payout_registry

ZERO = "0x0000000000000000000000000000000000000000"
REAL = "0x00000000000000000000000000000000000000a1"

MYSTERIUM = {
    "slug": "mysterium",
    "name": "MystNodes",
    "category": "bandwidth",
    "payout": {
        "model": "external",
        "chain": "polygon",
        "address_source": "manual",
        "address_read": {"command": ["true"], "pattern": "(.+)"},
    },
}
ENV_SVC = {
    "slug": "storj",
    "name": "Storj",
    "category": "storage",
    "payout": {"model": "external", "chain": "ethereum", "address_env": "WALLET"},
}


def _worker(wid: int, name: str, slugs: list[str]) -> dict:
    return {
        "id": wid,
        "name": name,
        "status": "online",
        "system_info": json.dumps({"docker_available": True}),
        "containers": json.dumps([{"slug": slug, "status": "running"} for slug in slugs]),
        "apps": "[]",
    }


def _run_registry(workers, reads_by_worker, specs_by_key=None):
    specs = specs_by_key or {}

    async def get_spec(slug, worker_id=None):
        if (slug, worker_id) in specs:
            return specs[(slug, worker_id)]
        return specs.get((slug, None))

    async def read_addresses(worker_id):
        return reads_by_worker.get(worker_id, [])

    with (
        patch("app.payout_registry.catalog.get_services", return_value=[MYSTERIUM, ENV_SVC]),
        patch(
            "app.payout_registry.database.get_deployments",
            new_callable=AsyncMock,
            return_value=[{"slug": "mysterium", "status": "running"}, {"slug": "storj", "status": "running"}],
        ),
        patch("app.payout_registry.database.list_workers", new_callable=AsyncMock, return_value=workers),
        patch("app.payout_registry.database.get_deployment_spec", side_effect=get_spec),
        patch("app.payout_registry.database.get_state_backups", new_callable=AsyncMock, return_value={}),
        patch("app.payout_registry.database.get_config", new_callable=AsyncMock, return_value={}),
    ):
        return asyncio.run(payout_registry.registry(read_addresses=read_addresses))


class TestAllZeroAddressIsNoAddress:
    def test_mysterium_and_env_zero_addresses_show_not_set_and_no_address(self):
        workers = [_worker(1, "A", ["mysterium", "storj"]), _worker(2, "B", ["mysterium"])]
        reads = {
            1: [{"slug": "mysterium", "address": ZERO}],
            2: [{"slug": "mysterium", "address": ZERO.upper().replace("0X", "0X")}],
        }
        specs = {("storj", 1): {"environment": {"WALLET": ZERO}}}
        reg = _run_registry(workers, reads, specs)
        assert reg["summary"]["needs_an_address"] == 2
        by_slug = {e["slug"]: e for e in reg["entries"]}
        for slug in ("mysterium", "storj"):
            row = by_slug[slug]
            assert row["address"] is None, row
            assert row["addresses"] == [], row
            assert row["address_missing"] is True, row
            assert row["address_unchecked"] is None, row

    def test_one_node_set_and_one_zero_names_the_unset_box(self):
        workers = [_worker(1, "A", ["mysterium"]), _worker(2, "B", ["mysterium"])]
        reads = {
            1: [{"slug": "mysterium", "address": ZERO}],
            2: [{"slug": "mysterium", "address": REAL}],
        }
        reg = _run_registry(workers, reads)
        row = {e["slug"]: e for e in reg["entries"]}["mysterium"]
        assert row["address"] == REAL
        assert row["address_missing"] is True
        assert row["address_missing_on"] == ["A"]
        assert row["address_unchecked"] is None

    def test_one_zero_node_and_one_silent_node_reports_both_missing_and_unchecked(self):
        workers = [_worker(1, "A", ["mysterium"]), _worker(2, "B", ["mysterium"])]
        reads = {
            1: [{"slug": "mysterium", "address": ZERO}],
            2: [],
        }
        reg = _run_registry(workers, reads)
        row = {e["slug"]: e for e in reg["entries"]}["mysterium"]
        assert row["address"] is None
        assert row["address_missing"] is True
        assert row["address_missing_on"] == ["A"]
        assert row["address_unchecked"] == "outside"

    def test_a_node_that_did_not_answer_stays_unchecked_not_missing(self):
        workers = [_worker(1, "A", ["mysterium"])]
        reg = _run_registry(workers, {1: []})
        row = {e["slug"]: e for e in reg["entries"]}["mysterium"]
        assert row["address"] is None
        assert row["address_missing"] is False
        assert row["address_unchecked"] == "outside"

    def test_collector_source_zero_address_is_treated_as_missing(self):
        svc = {"slug": "pool", "payout": {"model": "external", "address_source": "collector"}}
        row = payout_registry.entry(svc, None, deployed=True, configured_address=ZERO)
        assert row["address"] is None
        assert row["addresses"] == []
        assert row["address_missing"] is True

    def test_a_worker_answer_that_is_not_text_does_not_break_the_page(self):
        reg = _run_registry([_worker(1, "A", ["mysterium"])], {1: [{"slug": "mysterium", "address": 7}]})
        assert {e["slug"]: e for e in reg["entries"]}["mysterium"]["address_missing"] is False
