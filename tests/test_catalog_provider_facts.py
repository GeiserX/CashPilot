"""Catalog facts checked against the provider's own docs or image.

Each test names the source it was checked against. When a provider changes,
update the source, the date and the fact together.
"""

from pathlib import Path

import yaml

SERVICES_DIR = Path(__file__).resolve().parent.parent / "services"


def _service(path: str) -> dict:
    return yaml.safe_load((SERVICES_DIR / path).read_text(encoding="utf-8"))


def test_honeygain_pays_paypal_and_gift_cards_never_crypto():
    """Honeygain mode pays PayPal through Tipalti; JumpTask mode pays gift cards through GIFQ.

    https://support.honeygain.com/hc/en-us/articles/30688374419228-What-are-the-payout-methods
    (checked 2026-12-09). JumpTask turned its JMPT token into fixed-rate credits on
    2026-08-10, so no Honeygain cash-out is paid in crypto any more.
    """
    methods = _service("bandwidth/honeygain.yml")["payment"]["methods"]
    assert "crypto" not in methods
    assert methods == ["paypal", "giftcard"]


def test_honeygain_guide_lists_the_same_methods():
    guide = (SERVICES_DIR.parent / "docs" / "guides" / "honeygain.md").read_text(encoding="utf-8")
    assert "| Payment methods | Paypal, Giftcard |" in guide
