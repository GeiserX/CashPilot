"""HeroMiners Pearl: the catalog entry, and what its collector does that the Kaspa one does not.

tests/test_collector_herominers.py covers the reader both share.
"""

import importlib.util
import json
import pathlib

import httpx
import pytest
import yaml

from app import catalog, exchange_rates, payouts
from app.collectors import base, build_one, fully_configured_slugs, herominers

SLUG = "herominers-prl"
# Valid checksums over a made-up key: witness version 1 and version 2.
ADDRESS = "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu"
ADDRESS_V2 = "prl1zpcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqqc4mxh"
ROOT = pathlib.Path(__file__).resolve().parents[1]
ENTRY = ROOT / "services" / "mining" / "herominers-prl.yml"

_spec = importlib.util.spec_from_file_location("check_catalog_intake", ROOT / "scripts" / "check_catalog_intake.py")
CONTRACT = json.loads((ROOT / "tests/fixtures/collectors/herominers-prl.json").read_text(encoding="utf-8"))
intake = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(intake)


def _entry() -> dict:
    return yaml.safe_load(ENTRY.read_text(encoding="utf-8"))


def test_herominers_prl_passes_every_intake_rule():
    assert "TODO(scaffold)" not in ENTRY.read_text(encoding="utf-8")
    # new=False: once admitted, the entry may be retired (CI's --base run
    # refuses a provider added as dead).
    assert intake.intake_findings(_entry(), ROOT / "docs" / "guides", new=False) == []


def test_herominers_prl_is_not_on_the_intake_baseline():
    assert "herominers-prl" not in intake.load_baseline(intake.BASELINE)


def test_herominers_prl_states_the_terms_it_was_read_against():
    entry = _entry()
    assert entry["terms"]["url"] == "https://herominers.com/terms/"
    assert entry["terms"]["vm"] == "unstated"
    # HeroMiners has no accounts, so there is no referral code to carry.
    assert entry["referral"] == {
        "account": False,
        "program": False,
        "signup_url": "https://pearl.herominers.com/",
    }


async def _read(monkeypatch, address=ADDRESS, body=None):
    monkeypatch.setattr(herominers.time, "time", lambda: int(CONTRACT["sample"]["stats"]["lastShare"]) + 60)
    collector, missing = build_one(SLUG, {f"{SLUG}_address": address})
    assert collector is not None and not missing
    requests = []

    def reply(request):
        requests.append(request)
        return httpx.Response(200, json=CONTRACT["sample"] if body is None else body)

    async with httpx.AsyncClient(transport=httpx.MockTransport(reply)) as client:
        monkeypatch.setattr(collector, "_get_client", lambda **kwargs: client)
        return await collector.collect(), requests


@pytest.mark.asyncio
@pytest.mark.parametrize("address", [ADDRESS, ADDRESS_V2, f" {ADDRESS} "])
async def test_reads_the_unpaid_pearl_balance(monkeypatch, address):
    result, requests = await _read(monkeypatch, address)

    assert result.error is None and result.warning is None
    assert result.platform == SLUG
    assert result.currency == CONTRACT["currency"] == "PRL"
    assert result.balance == CONTRACT["parsed"]
    [request] = requests
    assert request.url.host == "pearl.herominers.com" and request.url.path == "/api/stats_address"
    assert dict(request.url.params) == {
        "address": address.strip(),
        "recentBlocksAmount": "0",
        "longpoll": "false",
    }


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "address",
    [
        ADDRESS + ".rig",
        ADDRESS[:-1],
        ADDRESS + "q",
        ADDRESS.upper(),
        ADDRESS.replace("prl1p", "prl1q"),  # witness version 0
        ADDRESS.replace("prl1p", "tprl1p"),
        ADDRESS[:-1] + "b",  # not in the bech32 alphabet
        ADDRESS + "&longpoll=true",
        "kaspa:qp5y3dq23g8nts03peqhvlq9xx4asd2mr84r22zqxqglkle7jf5qvrjsw5lkd",
    ],
)
async def test_an_address_that_is_not_pearl_is_never_sent(monkeypatch, address):
    result, requests = await _read(monkeypatch, address)

    assert requests == []
    assert result.error and "full PRL payout address" in result.error
    assert result.error_kind == base.KIND_AUTH


@pytest.mark.asyncio
async def test_a_pool_error_is_not_a_zero_balance(monkeypatch):
    result, _ = await _read(monkeypatch, body={"error": "Not found"})

    assert result.error and "no record of this address" in result.error
    assert result.error_kind is None


def test_registered_as_a_pearl_pool_with_a_one_prl_minimum():
    assert SLUG in fully_configured_slugs({f"{SLUG}_address": ADDRESS})
    service = catalog.get_service(SLUG)
    assert service["category"] == "mining" and service["docker"]["image"] == ""
    assert service["collector"]["accrual"] == "pool"
    assert service["payout"]["chain"] == "pearl" and service["payout"]["address_source"] == "collector"
    assert "PRL" in exchange_rates.CRYPTO_IDS
    drop = payouts.detect(1.25, 0.25, service, "PRL")
    assert drop and drop["amount"] == 1.0 and drop["confirmed"] is False
    assert payouts.detect(1.24999999, 0.25, service, "PRL") is None
