"""Trees App meets the catalog intake rules (scripts/check_catalog_intake.py).

Written by scripts/new_service.py. Add the facts this entry must keep below:
a pinned image, a referral code anchored in its link, a VM verdict.
"""

import importlib.util
import pathlib

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
ENTRY = ROOT / "services" / "depin" / "trees-app.yml"

_spec = importlib.util.spec_from_file_location("check_catalog_intake", ROOT / "scripts" / "check_catalog_intake.py")
intake = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(intake)


def _entry() -> dict:
    return yaml.safe_load(ENTRY.read_text(encoding="utf-8"))


def test_trees_app_passes_every_intake_rule():
    assert "TODO(scaffold)" not in ENTRY.read_text(encoding="utf-8")
    # new=False: once admitted, the entry may be retired (CI's --base run
    # refuses a provider added as dead).
    assert intake.intake_findings(_entry(), ROOT / "docs" / "guides", new=False) == []


def test_trees_app_is_not_on_the_intake_baseline():
    assert "trees-app" not in intake.load_baseline(intake.BASELINE)


def test_trees_app_referral_link_carries_our_code():
    ref = _entry()["referral"]
    assert ref["program"] is True
    assert ref["code"] == "Q73XKFB3"
    assert ref["signup_url"] == "https://api.trees.app/invite/?invite_code=Q73XKFB3"


def test_trees_app_vm_verdict_quotes_section_6():
    terms = _entry()["terms"]
    assert terms["url"] == "https://www.trees.app/terms-of-service"
    assert terms["vm"] == "ambiguous"
    assert "virtual machines, emulators, device farms" in terms["vm_quote"]


def test_trees_app_is_app_only_with_one_device_per_ip():
    data = _entry()
    assert data["docker"]["image"] == ""
    assert data["docker"]["platforms"] == []
    assert data["platforms"] == ["windows", "macos", "android", "ios"]
    reqs = data["requirements"]
    assert reqs["devices_per_ip"] == 1
    assert reqs["proxy_risk"] == {"source": "https://www.trees.app/terms-of-service"}
    assert "proxy_prohibited" not in reqs
    assert "payout_unverified" not in data
    assert data["status"] == "beta"


def test_trees_app_minimum_is_five_dollars():
    data = _entry()
    assert data["payment"]["minimum_payout"] == "$5"
    assert data["cashout"]["min_amount"] == 5.0
