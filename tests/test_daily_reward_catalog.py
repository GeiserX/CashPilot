"""The catalog's `daily_reward:` block (services/_schema.yml, app/catalog.validate_daily_reward)."""

from __future__ import annotations

import copy
import logging

import pytest
import yaml

from app import catalog

SERVICES_DIR = catalog.SERVICES_DIR


def _service(**reward) -> dict:
    block = {
        "exists": True,
        "what": "A prize once a day.",
        "window": "day",
        "claim": "dashboard",
        "url": "https://dash.acme.io/pot",
        "checked": "2026-12-09",
        "auto_claim": {
            "verdict": "forbidden",
            "source": "https://acme.io/terms",
            "clause": "no bots",
            "checked": "2026-12-09",
        },
    }
    block.update(reward)
    return {
        "slug": "acme",
        "website": "https://acme.io",
        "cashout": {"dashboard_url": "https://dash.acme.io/pay"},
        "referral": {"signup_url": "https://join.acme.io/r/x"},
        "daily_reward": block,
    }


def test_a_full_block_is_valid():
    assert catalog.validate_daily_reward(_service()) is None


def test_exists_false_is_only_a_dated_check():
    assert catalog.validate_daily_reward({"daily_reward": {"exists": False, "checked": "2026-12-09"}}) is None
    problem = catalog.validate_daily_reward({"daily_reward": {"exists": False, "checked": "2026-12-09", "what": "x"}})
    assert problem and "exists: false" in problem


def _auto(**over) -> dict:
    base = {"verdict": "allowed", "source": "https://acme.io/terms", "clause": "any software", "checked": "2026-12-09"}
    base.update(over)
    return {k: v for k, v in base.items() if v is not None}


@pytest.mark.parametrize(
    "override",
    [
        {"exists": "yes"},
        {"what": ""},
        {"what": "x" * 161},
        {"what": "Claim at {url}"},
        {"what": "<b>prize</b>"},
        {"how": "x" * 241},
        {"window": "week"},
        {"window": ["day"]},  # a YAML list: refused, never a TypeError that stops the catalog load
        {"claim": ["dashboard"]},
        {"auto_claim": _auto(verdict=["allowed"])},
        {"window": "rolling"},  # no hours
        {"window": "rolling", "hours": 0},
        {"window": "rolling", "hours": 745},
        {"window": "rolling", "hours": True},
        {"window": "day", "hours": 24},
        {"claim": "email"},
        {"url": "http://dash.acme.io/pot"},
        {"url": "https://acme-claim.io/pot"},  # a look-alike domain: fake claim sites exist
        {"checked": "2026-13-01"},
        {"checked": 20261209},
        {"source": "http://acme.io/pot"},
        {"auto_claim": None},
        {"auto_claim": "allowed"},  # a bare verdict, not a mapping
        {"url": "https://[acme.io/pot"},  # urlsplit refuses it: refused, never a crash
        {"auto_claim": _auto(source="https://[acme.io/terms")},
        {"auto_claim": _auto(verdict="maybe")},
        {"auto_claim": _auto(verdict="forbidden", clause=None)},
        {"auto_claim": _auto(source="https://")},
        {"auto_claim": _auto(checked="yesterday")},
        {"auto_claim": _auto(clause="x" * 401)},
        {"auto_claim": {**_auto(), "override": True}},
        {"confidence": "high"},
    ],
    ids=lambda o: f"{next(iter(o))}={next(iter(o.values()))!r}"[:40],
)
def test_a_bad_block_is_refused(override):
    data = _service(**override)
    if override.get("auto_claim", "") is None:
        del data["daily_reward"]["auto_claim"]
    assert catalog.validate_daily_reward(data)


@pytest.mark.parametrize("block", ["yes", ["exists"], None])
def test_a_block_that_is_not_a_mapping_is_refused(block):
    assert catalog.validate_daily_reward({"daily_reward": block}) == "daily_reward must be a mapping"


def test_a_registry_suffix_is_never_the_providers_domain():
    data = _service(url="https://attacker.co.uk/pot")
    data.update(website="https://acme.co.uk", cashout={}, referral={})
    assert "must be https on the domain" in catalog.validate_daily_reward(data)
    # The fix keeps sibling subdomains of a plain name.tld.
    assert catalog.validate_daily_reward(_service(url="https://www.acme.io/pot")) is None
    assert catalog.validate_daily_reward(_service(url="https://dashboard.acme.io/pot")) is None


def test_a_dashboard_claim_needs_a_link_but_an_app_claim_does_not():
    data = _service()
    del data["daily_reward"]["url"]
    assert "url is required" in catalog.validate_daily_reward(data)
    data["daily_reward"]["claim"] = "app"
    assert catalog.validate_daily_reward(data) is None


def test_only_forbidden_needs_a_clause():
    """Unknown may be terms nobody could read; allowed is usually "no rule against it"."""
    assert catalog.validate_daily_reward(_service(auto_claim=_auto(verdict="unknown", clause=None))) is None
    assert catalog.validate_daily_reward(_service(auto_claim=_auto(verdict="allowed", clause=None))) is None


def test_a_bad_block_is_dropped_and_the_service_still_loads(tmp_path, caplog):
    data = yaml.safe_load((SERVICES_DIR / "bandwidth" / "honeygain.yml").read_text())
    data["daily_reward"]["url"] = "https://honeygain-bonus.io/pot"
    with caplog.at_level(logging.WARNING):
        assert catalog._validate(data, tmp_path / "honeygain.yml") == []
    assert "daily_reward" not in data
    assert "daily_reward dropped" in caplog.text


def test_every_shipped_block_is_valid(caplog):
    """CI fails on any catalog warning; this names the block that would trip it."""
    shipped = 0
    for path in sorted(SERVICES_DIR.glob("*/*.yml")):
        data = yaml.safe_load(path.read_text())
        if "daily_reward" not in data:
            continue
        shipped += 1
        assert catalog.validate_daily_reward(copy.deepcopy(data)) is None, path.name
    assert shipped >= 7


def test_auto_claim_is_allowed_only_where_the_terms_were_read_and_allow_it():
    """The verdicts Sergio's lead signed off on (work/f2 research, 2026-12-09). A change here
    is a change to who CashPilotClub claims for, so it must be deliberate."""
    allowed = set()
    for path in SERVICES_DIR.glob("*/*.yml"):
        reward = yaml.safe_load(path.read_text()).get("daily_reward") or {}
        if (reward.get("auto_claim") or {}).get("verdict") == "allowed":
            allowed.add(path.stem)
    assert allowed == {"mysterium"}


def test_forbidden_providers_say_so():
    for slug, category in (("honeygain", "bandwidth"), ("teneo", "depin"), ("uprock", "depin")):
        reward = yaml.safe_load((SERVICES_DIR / category / f"{slug}.yml").read_text())["daily_reward"]
        assert reward["auto_claim"]["verdict"] == "forbidden", slug
        assert reward["auto_claim"]["clause"], slug


def test_what_and_how_are_translated_and_the_clause_is_not():
    strings = catalog.catalog_strings()
    assert "honeygain.daily_reward.what" in strings
    assert "honeygain.daily_reward.how" in strings
    assert not any("auto_claim" in key for key in strings)
