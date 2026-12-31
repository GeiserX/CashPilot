"""Cover every pool in Kryptex's CPU and GPU categories."""

import json
import re
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

from app import catalog

ROOT = Path(__file__).resolve().parents[1]
POOLS = {
    "kryptex-conflux": ("cfx", 2, "1% (PPS+)"),
    "kryptex-nexa": ("nexa", 2, "3% (PPS+)"),
    "kryptex-tari-cuckaroo29": ("xtm-c29", 2, "2% (PROP)"),
    "kryptex-tari-randomx": ("xtm-rx", 1, "2% (PROP)"),
}


@pytest.mark.parametrize("slug", POOLS)
def test_the_pool_loads_with_its_referral_and_documented_fees(slug):
    entry = catalog.get_service(slug)
    assert entry, f"Missing catalog entry for {slug}"
    pool, miner_fee, pool_fee = POOLS[slug]
    assert urlsplit(entry["website"]).path.endswith("/" + pool)
    referral = urlsplit(entry["referral"]["signup_url"])
    assert referral.hostname == "pool.kryptex.com"
    assert parse_qs(referral.query) == {"ref": ["2444cca8"]}
    assert entry["mining"]["dev_fee_percent"] == miner_fee
    assert entry["mining"]["pool_fee_note"].endswith(f"{pool_fee}.")
    assert (ROOT / "docs" / "guides" / f"{slug}.md").exists()
    for guide in ROOT.glob(f"docs/i18n/*/guides/{slug}.md"):
        locale = guide.parents[1].name
        strings = json.loads((ROOT / "app" / "i18n" / f"{locale}.json").read_text(encoding="utf-8"))
        # The app's own disclosure, or the one this language's other guides carry.
        disclosures = {f"<small>{strings['app.ref.note']['text']}</small>"}
        for other in guide.parent.glob("*.md"):
            if other.stem not in POOLS:
                disclosures.update(re.findall(r"^<small>.+</small>$", other.read_text(encoding="utf-8"), re.M))
        assert disclosures & set(guide.read_text(encoding="utf-8").splitlines()), guide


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
    assert entry["collector"]["type"] == "manual"
    assert entry["rating"]["verdicts"]["terms_fit"] == "fair"
    guide = ROOT / "docs" / "guides" / f"{slug}.md"
    text = guide.read_text(encoding="utf-8")
    assert "--user MINING_USERNAME/Worker1" in text
    instructions = text.split("```sh", 1)[0]
    assert "`MINING_USERNAME`" in instructions
    for allowed in ("32", "`A-Z`", "`a-z`", "`0-9`"):
        assert allowed in instructions
    verification = text.index("sha256sum -c -")
    unpack = text.index("tar -xzf lolMiner_v1.98a_Lin64.tar.gz")
    enter_directory = text.index("cd 1.98a")
    run = text.index("./lolMiner --algo")
    assert verification < unpack < enter_directory < run


@pytest.mark.parametrize("username", ["krxExample123", "KRXExample123", "krxExample123.worker", "examplewallet123"])
def test_tari_randomx_requires_an_account_username_without_a_worker_suffix(username):
    entry = catalog.get_service("kryptex-tari-randomx")
    field = next(field for field in entry["docker"]["env"] if field["key"] == "KRYPTEX_USERNAME")
    expected = username in {"krxExample123", "KRXExample123"}
    assert bool(re.fullmatch(field["pattern"], username)) == expected
