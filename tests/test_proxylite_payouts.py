"""Regression tests for ProxyLite regional payouts and circular rating citations."""

from __future__ import annotations

import json
import re
from pathlib import Path
from urllib.parse import urlparse

import yaml
from jinja2 import ChoiceLoader, DictLoader, Environment, FileSystemLoader

from app import catalog

ROOT = Path(__file__).resolve().parents[1]
SERVICES_DIR = ROOT / "services"
APP_JS = ROOT / "app" / "static" / "js" / "app.js"

# Pre-existing rating entries that still point at a service YAML under this repo.
# Entries may only be removed from this set as their sources are replaced with
# independent evidence; never add new ones.
_CIRCULAR_CATALOG_SOURCE_BASELINE: frozenset[tuple[str, str, str, str]] = frozenset(
    {
        ("anyone-protocol", "cons", "payout_terms", "services/depin/anyone-protocol.yml"),
        ("anyone-protocol", "cons", "privacy", "services/depin/anyone-protocol.yml"),
        ("anyone-protocol", "cons", "traffic_transparency", "services/depin/anyone-protocol.yml"),
        ("anyone-protocol", "pros", "identity_checks", "services/depin/anyone-protocol.yml"),
        ("anyone-protocol", "pros", "terms_fit", "services/depin/anyone-protocol.yml"),
        ("bitping", "cons", "payout_terms", "services/bandwidth/bitping.yml"),
        ("bitping", "pros", "identity_checks", "services/bandwidth/bitping.yml"),
        ("bytelixir", "cons", "payout_terms", "services/bandwidth/bytelixir.yml"),
        ("earnapp", "pros", "longevity", "services/bandwidth/earnapp.yml"),
        ("earnapp", "pros", "payout_terms", "services/bandwidth/earnapp.yml"),
        ("earnfm", "cons", "identity_checks", "services/bandwidth/earnfm.yml"),
        ("earnfm", "cons", "payout_terms", "services/bandwidth/earnfm.yml"),
        ("golem", "pros", "identity_checks", "services/compute/golem.yml"),
        ("honeygain", "cons", "identity_checks", "services/bandwidth/honeygain.yml"),
        ("honeygain", "cons", "payout_terms", "services/bandwidth/honeygain.yml"),
        ("iproyal", "cons", "identity_checks", "services/bandwidth/iproyal.yml"),
        ("iproyal", "cons", "payout_terms", "services/bandwidth/iproyal.yml"),
        ("iproyal", "pros", "payout_terms", "services/bandwidth/iproyal.yml"),
        ("mysterium", "cons", "payout_terms", "services/bandwidth/mysterium.yml"),
        ("mysterium", "pros", "identity_checks", "services/bandwidth/mysterium.yml"),
        ("proxybase", "pros", "identity_checks", "services/bandwidth/proxybase.yml"),
        ("proxybase", "pros", "terms_fit", "services/bandwidth/proxybase.yml"),
        ("proxybase-xyz", "cons", "payout_terms", "services/bandwidth/proxybase-xyz.yml"),
        ("proxybase-xyz", "cons", "traffic_transparency", "services/bandwidth/proxybase-xyz.yml"),
        ("proxybase-xyz", "pros", "terms_fit", "services/bandwidth/proxybase-xyz.yml"),
        ("repocket", "pros", "payout_terms", "services/bandwidth/repocket.yml"),
        ("sia-hostd", "cons", "account_safety", "services/storage/sia-hostd.yml"),
        ("sia-hostd", "cons", "payout_terms", "services/storage/sia-hostd.yml"),
        ("sia-hostd", "cons", "traffic_transparency", "services/storage/sia-hostd.yml"),
        ("sia-hostd", "pros", "identity_checks", "services/storage/sia-hostd.yml"),
        ("storj", "cons", "traffic_transparency", "services/storage/storj.yml"),
        ("swarm-bee", "cons", "traffic_transparency", "services/storage/swarm-bee.yml"),
        ("swarm-bee", "pros", "identity_checks", "services/storage/swarm-bee.yml"),
        ("traffmonetizer", "cons", "payout_terms", "services/bandwidth/traffmonetizer.yml"),
        ("traffmonetizer", "pros", "identity_checks", "services/bandwidth/traffmonetizer.yml"),
        ("urnetwork", "pros", "identity_checks", "services/bandwidth/urnetwork.yml"),
    }
)

_SELF_CATALOG_HOSTS = frozenset({"github.com", "www.github.com", "raw.githubusercontent.com"})
_SELF_CATALOG_REPO_PREFIX = "/geiserx/cashpilot/"
_SELF_CATALOG_SERVICE_SUFFIX_RE = re.compile(r"/(services/[^/]+/[^/]+\.ya?ml)$", re.I)


def _extract_circular_catalog_path(url: str) -> str | None:
    """Return the repo-relative service YAML path if *url* cites CashPilot's own catalog."""
    parsed = urlparse(url.strip())
    if (parsed.hostname or "").lower() not in _SELF_CATALOG_HOSTS:
        return None
    if not parsed.path.lower().startswith(_SELF_CATALOG_REPO_PREFIX):
        return None
    match = _SELF_CATALOG_SERVICE_SUFFIX_RE.search(parsed.path)
    return match.group(1) if match else None


def _circular_catalog_sources(services_dir: Path = SERVICES_DIR) -> set[tuple[str, str, str, str]]:
    found: set[tuple[str, str, str, str]] = set()
    for path in sorted(services_dir.glob("*/*.yml")):
        if path.name.startswith("_") or path.parent.name.startswith("_"):
            continue
        data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
        slug = str(data.get("slug") or path.stem)
        rating = data.get("rating") or {}
        for bucket in ("pros", "cons"):
            for item in rating.get(bucket) or []:
                src = str(item.get("source") or "").strip()
                if not src:
                    continue
                catalog_path = _extract_circular_catalog_path(src)
                if catalog_path:
                    found.add((slug, bucket, str(item.get("criterion") or ""), catalog_path))
    return found


def _render_service_detail_template(svc: dict) -> str:
    env = Environment(
        loader=ChoiceLoader(
            [
                DictLoader({"base.html": "{% block content %}{% endblock %}"}),
                FileSystemLoader(str(ROOT / "app" / "templates")),
            ]
        ),
        autoescape=True,
    )
    en = json.loads((ROOT / "app" / "i18n" / "en.json").read_text(encoding="utf-8"))

    def _t(key: str, **kwargs: object) -> str:
        text = en[key]
        for k, v in kwargs.items():
            text = text.replace("{" + k + "}", str(v))
        return text

    env.globals["t"] = _t
    env.globals["csp_nonce"] = lambda _req: "test-nonce"
    return env.get_template("service_detail.html").render(service=svc, request=None)


def test_circular_source_detector_catches_github_and_raw_urls():
    assert (
        _extract_circular_catalog_path(
            "https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxylite.yml"
        )
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path("https://github.com/GeiserX/CashPilot/raw/main/services/bandwidth/proxylite.yml")
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path(
            "https://github.com/GeiserX/CashPilot/raw/refs/heads/main/services/bandwidth/proxylite.yml"
        )
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path(
            "https://github.com/GeiserX/CashPilot/blob/fix/foo/services/bandwidth/proxylite.yml"
        )
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path(
            "https://www.github.com/geiserx/cashpilot/blob/main/services/bandwidth/proxylite.yml"
        )
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path(
            "https://raw.githubusercontent.com/GeiserX/CashPilot/main/services/bandwidth/proxylite.yml"
        )
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path(
            "https://raw.githubusercontent.com/GeiserX/CashPilot/refs/heads/main/services/bandwidth/proxylite.yml"
        )
        == "services/bandwidth/proxylite.yml"
    )
    assert (
        _extract_circular_catalog_path("https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md")
        is None
    )
    assert _extract_circular_catalog_path("https://proxylite.ru/privacy_policy.php?lang=en") is None


def test_no_new_circular_cashpilot_catalog_citations():
    """Rating pros/cons must not cite CashPilot's own service YAML as evidence."""
    current = _circular_catalog_sources()
    added = sorted(current - _CIRCULAR_CATALOG_SOURCE_BASELINE)
    assert not added, f"New circular catalog self-citations in rating evidence: {added}"
    stale = sorted(_CIRCULAR_CATALOG_SOURCE_BASELINE - current)
    assert not stale, f"Remove resolved entries from _CIRCULAR_CATALOG_SOURCE_BASELINE: {stale}"


def test_proxylite_catalog_uses_regional_methods_and_verified_minimums():
    svc = catalog.get_service("proxylite")
    assert svc is not None
    assert svc["payment"]["methods"] == ["sberbank", "phone_top_up", "yoomoney", "belarusian_cards"]
    assert svc["payment"]["minimum_payout"] == "1,000 coins (10 RUB); Belarusian cards 30,000 coins (300 RUB)"
    assert svc["cashout"]["min_amount"] is None
    assert svc["cashout"]["currency"] == "USD"
    assert "Our account" in svc["description"]
    assert "One account" not in svc["description"]
    assert svc["payout"]["model"] == "internal"
    assert svc["payout"]["notes"] == "Balance held by ProxyLite; withdrawn on request (checked 2026-12-31)."
    assert svc["referral"]["signup_url"] == "https://proxylite.ru/?r=KMUPRZIZ"
    assert svc["referral"]["code"] == "KMUPRZIZ"
    rating = svc["rating"]
    for bucket in ("pros", "cons"):
        for item in rating.get(bucket) or []:
            assert "$5" not in str(item.get("text") or "")
            assert "services/bandwidth/proxylite.yml" not in str(item.get("source") or "")


def test_proxylite_service_detail_template_renders_minimum_and_na_fallback():
    svc = catalog.get_service("proxylite")
    assert svc is not None
    html = _render_service_detail_template(svc)
    assert "sberbank, phone_top_up, yoomoney, belarusian_cards" in html
    assert (
        '<div class="detail-label">Minimum Payout</div>\n'
        '          <div class="detail-value">1,000 coins (10 RUB); Belarusian cards 30,000 coins (300 RUB)</div>'
        in html
    )
    assert (
        '<div class="detail-label">Payout Frequency</div>\n          <div class="detail-value">On request</div>' in html
    )

    blank_fields = {**svc, "payment": {**svc["payment"], "minimum_payout": "", "frequency": ""}}
    html_blank = _render_service_detail_template(blank_fields)
    assert '<div class="detail-label">Minimum Payout</div>\n          <div class="detail-value">N/A</div>' in html_blank
    assert (
        '<div class="detail-label">Payout Frequency</div>\n          <div class="detail-value">N/A</div>' in html_blank
    )


def test_proxylite_web_modal_falls_back_to_na_for_empty_minimum():
    app_js = APP_JS.read_text(encoding="utf-8")
    modal = app_js.split("function renderServiceDetail", 1)[1].split("\n  function ", 1)[0]
    assert "(svc.payment?.methods || []).join(', ') || t('app.detail.na')" in modal
    assert "svc.payment?.minimum_payout || t('app.detail.na')" in modal

    en = json.loads((ROOT / "app" / "i18n" / "en.json").read_text(encoding="utf-8"))
    svc = catalog.get_service("proxylite")
    assert svc is not None

    empty_min_fixture = {**svc, "payment": {**svc["payment"], "minimum_payout": ""}}
    methods = ", ".join(empty_min_fixture["payment"]["methods"]) or en["app.detail.na"]
    minimum_empty = empty_min_fixture["payment"]["minimum_payout"] or en["app.detail.na"]
    rendered_empty = en["app.detail.payout_value"].replace("{methods}", methods).replace("{min}", minimum_empty)
    assert rendered_empty == "sberbank, phone_top_up, yoomoney, belarusian_cards (min N/A)"

    minimum_real = svc["payment"]["minimum_payout"] or en["app.detail.na"]
    rendered_real = en["app.detail.payout_value"].replace("{methods}", methods).replace("{min}", minimum_real)
    assert (
        rendered_real == "sberbank, phone_top_up, yoomoney, belarusian_cards "
        "(min 1,000 coins (10 RUB); Belarusian cards 30,000 coins (300 RUB))"
    )


def test_proxylite_guide_and_index_drop_unverified_five_dollar_minimum():
    guide = (ROOT / "docs" / "guides" / "proxylite.md").read_text(encoding="utf-8")
    assert "| Minimum payout | 1,000 coins (10 RUB); Belarusian cards 30,000 coins (300 RUB) |" in guide
    assert "2026-12-31" in guide
    assert "3,000 coins" in guide
    assert "30,000 coins" in guide
    assert "$5" not in guide
    assert "https://proxylite.ru/?r=KMUPRZIZ" in guide
    index = (ROOT / "docs" / "guides" / "index.md").read_text(encoding="utf-8")
    assert (
        "| [ProxyLite](proxylite.md) | — | Docker | 1,000 coins (10 RUB); Belarusian cards 30,000 coins (300 RUB) | active |"
        in index
    )
