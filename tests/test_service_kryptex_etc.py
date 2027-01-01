"""Kryptex Pool (Ethereum Classic) meets the catalog intake rules (scripts/check_catalog_intake.py).

Written by scripts/new_service.py. Add the facts this entry must keep below:
a pinned image, a referral code anchored in its link, a VM verdict.
"""

import importlib.util
import pathlib
import re

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
ENTRY = ROOT / "services" / "mining" / "kryptex-etc.yml"

_spec = importlib.util.spec_from_file_location("check_catalog_intake", ROOT / "scripts" / "check_catalog_intake.py")
intake = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(intake)


def _entry() -> dict:
    return yaml.safe_load(ENTRY.read_text(encoding="utf-8"))


def test_kryptex_etc_passes_every_intake_rule():
    assert "TODO(scaffold)" not in ENTRY.read_text(encoding="utf-8")
    # new=False: once admitted, the entry may be retired (CI's --base run
    # refuses a provider added as dead).
    assert intake.intake_findings(_entry(), ROOT / "docs" / "guides", new=False) == []


def test_kryptex_etc_is_not_on_the_intake_baseline():
    assert "kryptex-etc" not in intake.load_baseline(intake.BASELINE)


def test_kryptex_etc_keeps_the_referral_and_has_no_payout_unverified_flag():
    entry = _entry()
    assert entry["status"] == "active"
    assert "payout_unverified" not in entry
    assert entry["referral"]["code"] == "2444cca8"
    assert entry["referral"]["signup_url"] == "https://pool.kryptex.com/?ref=2444cca8"


def test_kryptex_etc_records_the_terms_and_no_proxy_rule():
    entry = _entry()
    assert entry["terms"] == {
        "url": "https://www.kryptex.com/terms-and-conditions",
        "checked": "2026-12-09",
        "vm": "unstated",
    }
    # The Kryptex terms have no proxy or VPN clause, so neither key is set.
    assert "proxy_prohibited" not in entry["requirements"]
    assert "proxy_risk" not in entry["requirements"]


def test_kryptex_etc_mines_etchash_with_the_pinned_srbminer_image():
    entry = _entry()
    srb = yaml.safe_load((ROOT / "services" / "mining" / "srbminer-multi.yml").read_text(encoding="utf-8"))
    assert entry["docker"]["image"] == srb["docker"]["image"]
    assert entry["docker"]["gpu"] == {"vendor": "nvidia", "count": 1}
    assert entry["docker"]["runtime"] == "runc"
    assert entry["requirements"]["gpu"] is True
    assert entry["docker"]["volumes"] == ["kryptex-etc-cache:/var/lib/srbminer"]
    assert entry["docker"]["command"].split() == [
        "--disable-cpu",
        "--algorithm",
        "etchash",
        "--pool",
        "etc.kryptex.network:8033",
        "--tls",
        "true",
        "--wallet",
        "${KRYPTEX_EMAIL}/${WORKER_NAME}",
        "--log-file",
        "/dev/stdout",
    ]
    # SRBMiner-Multi 3.9.0 README: etchash carries a 0.65% fee.
    assert entry["mining"]["dev_fee_percent"] == 0.65
    assert entry["mining"]["dev_fee_source"].endswith("/blob/3.9.0/README.md")
    assert "1% Ethereum Classic PPS+" in entry["mining"]["pool_fee_note"]


def test_kryptex_etc_worker_name_follows_kryptex_rule():
    field = next(f for f in _entry()["docker"]["env"] if f["key"] == "WORKER_NAME")
    assert re.fullmatch(field["pattern"], "MyRig1")
    assert re.fullmatch(field["pattern"], "a" * 32)
    for bad in ("a" * 33, "rig-2", "rig_2", "rig 2", ""):
        assert not re.fullmatch(field["pattern"], bad)


def test_kryptex_etc_is_honest_about_gpu_earnings():
    entry = _entry()
    assert entry["earnings"]["monthly_high"] <= 1
    assert entry["rating"]["verdicts"]["earnings_realism"] == "fair"
    assert any(con["criterion"] == "earnings_realism" and "useless" in con["text"] for con in entry["rating"]["cons"])
