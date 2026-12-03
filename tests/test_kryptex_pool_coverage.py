"""Cover every pool in Kryptex's CPU and GPU categories."""

from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

from app import catalog

ROOT = Path(__file__).resolve().parents[1]
POOLS = {
    "kryptex-conflux": ("cfx", 2),
    "kryptex-nexa": ("nexa", 2),
    "kryptex-tari-cuckaroo29": ("xtm-c29", 2),
    "kryptex-tari-randomx": ("xtm-rx", 1),
}


@pytest.mark.parametrize("slug", POOLS)
def test_the_pool_loads_with_its_referral_and_documented_fees(slug):
    entry = catalog.get_service(slug)
    assert entry, f"Missing catalog entry for {slug}"
    pool, miner_fee = POOLS[slug]
    assert urlsplit(entry["website"]).path.endswith("/" + pool)
    referral = urlsplit(entry["referral"]["signup_url"])
    assert referral.hostname == "pool.kryptex.com"
    assert parse_qs(referral.query) == {"ref": ["2444cca8"]}
    assert entry["mining"]["dev_fee_percent"] == miner_fee
    assert entry["mining"]["pool_fee_note"]
    assert (ROOT / "docs" / "guides" / f"{slug}.md").exists()


def test_tari_randomx_uses_the_published_xmrig_image_and_tari_tls_pool():
    entry = catalog.get_service("kryptex-tari-randomx")
    xmr = catalog.get_service("kryptex-xmr")
    assert entry["docker"]["image"] == xmr["docker"]["image"]
    assert "--algo=rx/0" in entry["docker"]["command"]
    assert "stratum+ssl://xtm-rx.kryptex.network:8038" in entry["docker"]["command"]
    assert "--coin=XMR" not in entry["docker"]["command"]


@pytest.mark.parametrize("slug", ["kryptex-conflux", "kryptex-nexa", "kryptex-tari-cuckaroo29"])
def test_gpu_catalog_entries_do_not_offer_an_unverified_docker_image(slug):
    entry = catalog.get_service(slug)
    assert not entry["docker"]["image"]
    assert entry["requirements"]["gpu"] is True
