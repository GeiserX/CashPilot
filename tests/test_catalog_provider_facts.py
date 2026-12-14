"""Catalog facts checked against the provider's own docs or image.

Each test names the source it was checked against. When a provider changes,
update the source, the date and the fact together.
"""

from pathlib import Path

import yaml

from app import main

SERVICES_DIR = Path(__file__).resolve().parent.parent / "services"


def _service(path: str) -> dict:
    return yaml.safe_load((SERVICES_DIR / path).read_text(encoding="utf-8"))


def test_honeygain_pays_paypal_gift_cards_and_crypto_with_mode_minimums():
    """Honeygain mode pays PayPal via Tipalti ($20 minimum); JumpTask mode pays
    gift cards, prepaid wallets, and crypto (BTC, ETH, TRX, USDC) via GIFQ
    ($0.50 minimum, $1 first payout).

    https://jumptask.io/blog/jumptask-new-payout-system/ and
    https://jumptask.io/payouts/ (checked 2026-12-14). JumpTask retired JMPT on
    2026-08-10 in favour of fixed-rate credits (1,000 credits = $1.00), while
    keeping crypto cash-outs through GIFQ.
    """
    payment = _service("bandwidth/honeygain.yml")["payment"]
    assert payment["methods"] == ["paypal", "giftcard", "crypto"]
    assert "$20" in payment["minimum_payout"]
    assert "$0.50" in payment["minimum_payout"]
    assert "$1" in payment["minimum_payout"]


def test_honeygain_guide_lists_the_same_methods_and_minimums():
    guide = (SERVICES_DIR.parent / "docs" / "guides" / "honeygain.md").read_text(encoding="utf-8")
    assert "| Payment methods | Paypal, Giftcard, Crypto |" in guide
    assert "| Minimum payout | $20 (Honeygain mode / PayPal); $0.50 via JumpTask ($1 first payout) |" in guide


def test_bitping_mounts_the_daemon_data_dir():
    """bitpingd keeps its session and node keypair in ~/.bitpingd/node.db, and HOME is /root.

    https://bitping.com/help/nodes/installing-the-node mounts the volume at
    /root/.bitpingd (checked 2026-12-09). /root/.bitping is never written, so a
    recreated container lost its session and logged in again.
    """
    docker = _service("bandwidth/bitping.yml")["docker"]
    assert docker["volumes"] == ["bitping-data:/root/.bitpingd"]


def test_an_existing_bitping_deployment_moves_to_the_new_mount_on_redeploy():
    """The volume keeps its name, so a redeploy swaps the target and keeps no stale mount."""
    catalog_spec = {
        "image": "bitping/bitpingd",
        "env": {},
        "volumes": {"bitping-data": {"bind": "/root/.bitpingd", "mode": "rw"}},
    }
    recorded = {
        "image": "bitping/bitpingd",
        "env": {},
        "volumes": {"bitping-data": {"bind": "/root/.bitping", "mode": "rw"}},
    }
    merged, _ = main._merge_recorded_spec(catalog_spec, recorded, {}, {})
    assert merged["volumes"] == {"bitping-data": {"bind": "/root/.bitpingd", "mode": "rw"}}


def test_storj_asks_for_a_550gb_disk_for_its_500gb_minimum():
    """Storj's minimum shared space is 500 GB, on a disk of at least 550 GB (10% overhead).

    https://storj.dev/node/concepts: "The minimum storage shared requirement is
    500 GB, meaning you need a disk of at least 550 GB to allow for the 10%
    overhead." (checked 2026-12-09). The catalog states the disk size.
    """
    storj = _service("storage/storj.yml")
    assert storj["requirements"]["min_storage"] == "550GB"
