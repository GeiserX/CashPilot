"""Kryptex Pool GPU coins mined with the shipped SRBMiner-Multi image."""

from __future__ import annotations

import json
import re
import shlex
from pathlib import Path
from unittest.mock import AsyncMock
from urllib.parse import parse_qs, urlsplit

import pytest
from fastapi import HTTPException

from app import catalog, exchange_rates, main, orchestrator, preflight

ROOT = Path(__file__).resolve().parents[1]
GPU = {"vendor": "nvidia", "count": 1, "rocm": False}
EMAIL = "miner+rig@example.com"
# A Cyprus-1 Quai-ledger address: shard byte 0x00, ledger bit 0 in the next byte.
QUAI_ADDRESS = "0x003a" + "ab" * 18

# SRBMiner-Multi 3.9.0 README fee per algorithm, the release in the image tag.
SRB_FEES = {"kawpow": 0.85, "autolykos2": 1, "xelishashv3": 1.5}

# slug: (ticker, algorithm, pool host:port, pool fee)
COINS = {
    "kryptex-ravencoin": ("RVN", "kawpow", "rvn.kryptex.network:8031", "1% Ravencoin PPS+"),
    "kryptex-ergo": ("ERG", "autolykos2", "erg.kryptex.network:8021", "1% Ergo PPS+"),
    "kryptex-xelis": ("XEL", "xelishashv3", "xel.kryptex.network:8019", "1% Xelis PROP"),
    "kryptex-quai": ("QUAI", "kawpow", "quai-kawpow.kryptex.network:8043", "1% Quai PROP"),
}
EMAIL_COINS = [slug for slug in COINS if slug != "kryptex-quai"]


def _service(slug):
    entry = catalog.get_service(slug)
    assert entry is not None
    return entry


def _fee_text(fee):
    return f"{fee:g}%"


@pytest.mark.parametrize("slug", COINS)
def test_each_coin_keeps_the_referral_and_states_both_fees(slug):
    service = _service(slug)
    ticker, algo, _, pool_fee = COINS[slug]
    assert catalog._validate(service, Path(f"{slug}.yml")) == []
    signup = urlsplit(service["referral"]["signup_url"])
    assert (signup.scheme, signup.netloc) == ("https", "pool.kryptex.com")
    assert parse_qs(signup.query)["ref"] == [service["referral"]["code"]] == ["2444cca8"]

    fee = service["mining"]["dev_fee_percent"]
    assert fee == SRB_FEES[algo]
    assert service["mining"]["dev_fee_source"].endswith("/blob/3.9.0/README.md")
    note = service["mining"]["pool_fee_note"]
    assert f"SRBMiner-Multi charges a {_fee_text(fee)} miner fee" in note
    assert pool_fee in note
    cons = [con["text"] for con in service["rating"]["cons"]]
    assert any(_fee_text(fee) in text and "miner fee" in text for text in cons)

    assert service["payment"]["currency"] == ticker
    assert ticker in exchange_rates.CRYPTO_IDS


@pytest.mark.parametrize("slug", COINS)
def test_each_coin_runs_the_pinned_srbminer_image_with_its_own_cache(slug):
    service = _service(slug)
    srb = _service("srbminer-multi")
    assert service["docker"]["image"] == srb["docker"]["image"]
    assert "@sha256:" in service["docker"]["image"]
    volumes = {_service(other)["docker"]["volumes"][0] for other in COINS}
    assert len(volumes) == len(COINS)
    assert service["docker"]["volumes"][0].endswith(":/var/lib/srbminer")


@pytest.mark.parametrize("slug", EMAIL_COINS)
def test_email_coins_credit_btc_on_the_kryptex_account(slug):
    service = _service(slug)
    assert service["payment"]["crypto_token"] == "BTC"
    assert service["payout"]["model"] == "internal"
    assert service["cashout"]["method"] == "redirect"


def test_quai_pays_a_wallet_because_kryptex_does_not_convert_it_yet():
    service = _service("kryptex-quai")
    assert service["payout"] == {"model": "external", "address_env": "WALLET", "address_source": "env"}
    assert service["payment"]["crypto_token"] == "QUAI"
    assert service["referral"]["account"] is False
    assert service["cashout"]["min_amount"] == 100
    assert [field["key"] for field in service["docker"]["env"]] == ["WALLET", "WORKER_NAME"]
    assert any("does not convert Quai to Bitcoin yet" in con["text"] for con in service["rating"]["cons"])
    # Kryptex pays Quai only to shard Cyprus-1, so both the form and the guide say so.
    wallet = next(field for field in service["docker"]["env"] if field["key"] == "WALLET")
    assert "Cyprus-1" in wallet["description"]
    assert "The check covers only the format and shard" in wallet["description"]
    assert "Pelagus or Koala" in wallet["description"]
    guide = " ".join((ROOT / "docs/guides/kryptex-quai.md").read_text().split())
    assert "Kryptex pays only to Cyprus-1" in guide
    assert "CashPilotClub checks only the address format and shard" in guide
    assert "an Ethereum address can look the same and would lose the payouts" in guide


def test_quai_format_check_cannot_rule_out_an_ethereum_address():
    wallet = next(field for field in _service("kryptex-quai")["docker"]["env"] if field["key"] == "WALLET")
    # This is an Ethereum mainnet address with the same leading bytes. A format
    # check cannot tell which network it came from, so the warning must stay.
    assert re.fullmatch(wallet["pattern"], "0x00000000219ab540356cBB839Cbe05303d7705Fa")


async def _deploy(monkeypatch, slug, env):
    class ReachedWorker(Exception):
        """Stop once the UI hands the request to the worker client."""

    worker = {"system_info": json.dumps({"gpu_grants": {slug: GPU}})}
    send = AsyncMock(side_effect=ReachedWorker)
    monkeypatch.setattr(main, "_resolve_worker_id", AsyncMock(return_value=1))
    monkeypatch.setattr(main.database, "get_worker", AsyncMock(return_value=worker))
    monkeypatch.setattr(main.database, "get_deployment_spec", AsyncMock(return_value=None))
    monkeypatch.setattr(main, "_reserve_pending_identities", AsyncMock(return_value=[]))
    monkeypatch.setattr(main, "_proxy_worker_deploy", send)
    try:
        await main._deploy(slug, main.DeployRequest(env=env), 1)
    except ReachedWorker:
        return send.await_args.args
    raise AssertionError("the deploy never reached the worker")


def _expected(algo, pool, user):
    return [
        "--disable-cpu",
        "--algorithm",
        algo,
        "--pool",
        pool,
        "--tls",
        "true",
        "--wallet",
        user,
        "--log-file",
        "/dev/stdout",
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("slug", EMAIL_COINS)
async def test_email_coin_deploy_logs_in_as_email_slash_worker_over_tls(monkeypatch, slug):
    _, algo, pool, _ = COINS[slug]
    worker_id, sent_slug, spec = await _deploy(monkeypatch, slug, {"KRYPTEX_EMAIL": EMAIL, "WORKER_NAME": "rig-2"})
    assert (worker_id, sent_slug) == (1, slug)
    assert orchestrator.gpu_grant_for_deploy(slug, spec["image"], 1) == GPU
    assert shlex.split(spec["command"]) == _expected(algo, pool, f"{EMAIL}/rig-2")
    # The TLS port is the 80xx twin of the pool's documented 70xx TCP port.
    assert re.fullmatch(r"[a-z-]+\.kryptex\.network:80\d\d", pool)


@pytest.mark.asyncio
async def test_quai_deploy_logs_in_as_address_slash_worker_over_tls(monkeypatch):
    _, algo, pool, _ = COINS["kryptex-quai"]
    _, _, spec = await _deploy(monkeypatch, "kryptex-quai", {"WALLET": QUAI_ADDRESS, "WORKER_NAME": "rig-2"})
    assert shlex.split(spec["command"]) == _expected(algo, pool, f"{QUAI_ADDRESS}/rig-2")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("slug", "env", "error"),
    [
        ("kryptex-ravencoin", {}, "Missing required fields: Kryptex account email, Worker name"),
        (
            "kryptex-ergo",
            {"KRYPTEX_EMAIL": "miner@example.com/rig", "WORKER_NAME": "rig"},
            "Invalid value for: Kryptex account email",
        ),
        (
            "kryptex-xelis",
            {"KRYPTEX_EMAIL": EMAIL, "WORKER_NAME": "rig --algorithm kawpow"},
            "Invalid value for: Worker name",
        ),
        ("kryptex-quai", {"WALLET": EMAIL, "WORKER_NAME": "rig"}, "Invalid value for: Quai address"),
        ("kryptex-quai", {"WALLET": QUAI_ADDRESS + "/x", "WORKER_NAME": "rig"}, "Invalid value for: Quai address"),
        # Kryptex pays only Cyprus-1 Quai addresses: an EVM/MetaMask address, another
        # shard (0x01 = Cyprus-2) and a Cyprus-1 Qi address (ledger bit set) are refused.
        ("kryptex-quai", {"WALLET": "0x" + "ab" * 20, "WORKER_NAME": "rig"}, "Invalid value for: Quai address"),
        ("kryptex-quai", {"WALLET": "0x013a" + "ab" * 18, "WORKER_NAME": "rig"}, "Invalid value for: Quai address"),
        ("kryptex-quai", {"WALLET": "0x0080" + "ab" * 18, "WORKER_NAME": "rig"}, "Invalid value for: Quai address"),
    ],
)
async def test_bad_logins_are_refused_before_the_worker(monkeypatch, slug, env, error):
    worker = {"system_info": json.dumps({"gpu_grants": {slug: GPU}})}
    send = AsyncMock()
    monkeypatch.setattr(main, "_resolve_worker_id", AsyncMock(return_value=1))
    monkeypatch.setattr(main.database, "get_worker", AsyncMock(return_value=worker))
    monkeypatch.setattr(main.database, "get_deployment_spec", AsyncMock(return_value=None))
    monkeypatch.setattr(main, "_reserve_pending_identities", AsyncMock(return_value=[]))
    monkeypatch.setattr(main, "_proxy_worker_deploy", send)
    with pytest.raises(HTTPException) as exc:
        await main._deploy(slug, main.DeployRequest(env=env), 1)
    assert exc.value.status_code == 400
    assert exc.value.detail == error
    send.assert_not_called()


@pytest.mark.parametrize("slug", COINS)
def test_a_second_copy_shares_the_gpu(slug):
    result = preflight.assess(_service(slug), already_deployed_slugs={slug})
    messages = [finding["message"] for finding in result["findings"]]
    assert any("only one copy can run" in message for message in messages)


def test_the_mining_page_lists_every_kryptex_coin_with_both_fees_and_ranks_none():
    page = (ROOT / "docs/mining.md").read_text()
    section = page.split("## Kryptex Pool coins", 1)[1].split("\n## ", 1)[0]
    rows = [line for line in section.splitlines() if line.startswith("| ") and "guides/" in line]
    kryptex = [svc for svc in catalog.get_services() if svc["slug"].startswith("kryptex-")]
    assert len(rows) == len(kryptex)
    for svc in kryptex:
        row = next(line for line in rows if f"(guides/{svc['slug']}.md)" in line)
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        assert cells[2] == _fee_text(svc["mining"]["dev_fee_percent"]), svc["slug"]
        assert cells[3].split()[0] in svc["mining"]["pool_fee_note"], svc["slug"]
    assert "We have not measured net earnings" in section
    assert "ranks nothing" in section
    coins = [row.split("|")[1].strip() for row in rows]
    assert coins == sorted(coins)
