from __future__ import annotations

import json
import shlex
from unittest.mock import AsyncMock
from urllib.parse import parse_qs, urlsplit

import pytest
from fastapi import HTTPException

from app import catalog, exchange_rates, main, orchestrator, preflight

SLUG = "kryptex-quantus"
EMAIL = "miner+rig@example.com"
GPU = {"vendor": "nvidia", "count": 1, "rocm": False}


@pytest.fixture
def service():
    entry = catalog.get_service(SLUG)
    assert entry is not None
    return entry


def test_quantus_uses_the_referral_and_keeps_payouts_on_account(service):
    signup = urlsplit(service["referral"]["signup_url"])
    assert (signup.scheme, signup.netloc) == ("https", "pool.kryptex.com")
    assert parse_qs(signup.query)["ref"] == [service["referral"]["code"]] == ["2444cca8"]
    assert service["mining"]["dev_fee_percent"] == 0
    assert service["payment"]["currency"] == "QTC"
    assert exchange_rates.CRYPTO_IDS["QTC"] == "quantus"
    assert service["payment"]["crypto_token"] == "BTC"
    assert service["payout"]["model"] == "internal"
    assert service["collector"]["type"] == "manual"


def test_quantus_runs_the_same_pinned_krig_image_as_pearl(service):
    pearl = catalog.get_service("kryptex-pearl")
    assert service["docker"]["image"] == pearl["docker"]["image"]
    assert "@sha256:" in service["docker"]["image"]
    # Each entry keeps its own download cache, so two GPUs can mine both coins.
    assert service["docker"]["volumes"] != pearl["docker"]["volumes"]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("env", "error"),
    [
        ({}, "Missing required fields: Kryptex account email, Worker name"),
        ({"KRYPTEX_EMAIL": "miner@example.com/rig", "WORKER_NAME": "rig"}, "Invalid value for: Kryptex account email"),
        ({"KRYPTEX_EMAIL": EMAIL, "WORKER_NAME": "rig --coin pearl"}, "Invalid value for: Worker name"),
        ({"KRYPTEX_EMAIL": EMAIL, "WORKER_NAME": "rig-2"}, None),
    ],
)
async def test_quantus_deploy_mines_quantus_over_tls(monkeypatch, service, env, error):
    class ReachedWorker(Exception):
        """Stop once the UI hands the request to the worker client."""

    worker = {"system_info": json.dumps({"gpu_grants": {SLUG: GPU}})}
    send = AsyncMock(side_effect=ReachedWorker)
    monkeypatch.setattr(main, "_resolve_worker_id", AsyncMock(return_value=1))
    monkeypatch.setattr(main.database, "get_worker", AsyncMock(return_value=worker))
    monkeypatch.setattr(main.database, "get_deployment_spec", AsyncMock(return_value=None))
    monkeypatch.setattr(main, "_reserve_pending_identities", AsyncMock(return_value=[]))
    monkeypatch.setattr(main, "_proxy_worker_deploy", send)

    if error:
        with pytest.raises(HTTPException) as exc:
            await main._deploy(SLUG, main.DeployRequest(env=env), 1)
        assert exc.value.status_code == 400
        assert exc.value.detail == error
        send.assert_not_called()
        return

    with pytest.raises(ReachedWorker):
        await main._deploy(SLUG, main.DeployRequest(env=env), 1)
    worker_id, slug, spec = send.await_args.args
    assert (worker_id, slug) == (1, SLUG)
    assert orchestrator.gpu_grant_for_deploy(SLUG, spec["image"], 1) == GPU
    assert shlex.split(spec["command"]) == [
        "--coin",
        "quantus",
        "--url",
        "stratum+ssl://qtc.kryptex.network:8049",
        "--user",
        f"{EMAIL}/rig-2",
        "--no-rocm",
        "--no-intel",
    ]


def test_a_second_quantus_copy_shares_the_gpu(service):
    result = preflight.assess(service, already_deployed_slugs={SLUG})
    messages = [f["message"] for f in result["findings"]]
    assert any("only one copy can run" in message for message in messages)
