"""N03: a saved price with no exchange rate is not reported as a missing price.

When the tariff's currency had no rate to USD, the economics endpoint passed
None as the price, and the machine's sentence said "Without your electricity
price ...", right under "Electricity price saved". The price was there; the
rate was not. A machine whose draw is known now says it lacks an exchange rate
for the tariff currency; one with no draw still says the draw is missing,
because that is what the owner can fix first.
"""

from __future__ import annotations

import json
from pathlib import Path

from app import machine_economics

ROOT = Path(__file__).resolve().parent.parent


def _summary(**kw) -> str:
    return machine_economics.assess_machine(name="local", monthly_gross=3.0, **kw)["summary"]


def test_a_price_with_no_rate_asks_for_the_rate_not_the_price():
    text = _summary(watts=20.0, price_per_kwh=None, price_unpriced=True)
    assert "exchange rate for your tariff currency" in text
    assert "your electricity price" not in text


def test_a_missing_draw_is_still_named_first():
    text = _summary(watts=None, price_per_kwh=None, price_unpriced=True)
    assert "this machine's power draw" in text


def test_no_price_at_all_still_asks_for_the_price():
    text = _summary(watts=20.0, price_per_kwh=None)
    assert "your electricity price" in text


def test_a_rented_box_says_the_same():
    out = machine_economics.assess_machine(
        name="vps", monthly_gross=3.0, watts=20.0, price_per_kwh=None, price_unpriced=True, rent=5.0
    )
    assert "exchange rate for your tariff currency" in out["summary"]


def test_every_locale_has_the_rate_branch():
    keys = ("machine_economics.earned_last_month_without_cashpilot", "machine_economics.rent_power_unknown")
    for path in sorted((ROOT / "app" / "i18n").glob("*.json")):
        table = json.loads(path.read_text(encoding="utf-8"))
        for key in keys:
            text = table[key] if path.stem == "en" else table[key]["text"]
            assert " rate {" in text, (path.name, key)


def test_the_endpoint_passes_the_unpriced_tariff_for_machines_and_devices():
    source = (ROOT / "app" / "main.py").read_text(encoding="utf-8")
    assert source.count("price_unpriced=bool(price) and not fx_ok") == 2
