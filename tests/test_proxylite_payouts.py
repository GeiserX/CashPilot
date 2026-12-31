"""Regression tests for ProxyLite regional payouts and circular rating citations."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path
from urllib.parse import urlparse

import pytest
import yaml
from jinja2 import ChoiceLoader, DictLoader, Environment, FileSystemLoader

from app import catalog
from tests.i18n_source import NODE_T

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

_SELF_CATALOG_SOURCE_RE = re.compile(r"^/GeiserX/CashPilot/(?:blob|raw|tree)/[^/]+/(services/.+\.ya?ml)$", re.I)

_DETAIL_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  function renderServiceDetail(');
if (from < 0) { console.log(JSON.stringify({ error: 'renderServiceDetail moved' })); process.exit(0); }
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4).trim();
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const known = { t: globalThis.t, escapeHtml: esc, categoryLabel: c => c, _isOwner: true, _canWrite: true, globalThis,
  JSON, Object, Array, String, Number, Math, Set, Map, Boolean, encodeURIComponent, undefined };
const env = new Proxy(known, { has: () => true, get: (o, k) => (k in o ? o[k] : k === Symbol.unscopables ? undefined : () => '') });
const render = new Function('env', `with (env) { return (${body}); }`)(env);
const html = render(JSON.parse(process.argv[process.argv.length - 1]), []);
const facts = {};
for (const m of html.matchAll(/<div class="detail-label">([^<]*)<\/div>\s*<div class="detail-value">([^<]*)<\/div>/g)) facts[m[1]] = m[2];
console.log(JSON.stringify(facts));
"""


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
                parsed = urlparse(src)
                if parsed.hostname and parsed.hostname.lower() in {"github.com", "raw.githubusercontent.com"}:
                    m = _SELF_CATALOG_SOURCE_RE.match(parsed.path)
                    if m:
                        found.add((slug, bucket, str(item.get("criterion") or ""), m.group(1)))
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


def test_no_new_circular_cashpilot_catalog_citations():
    """Rating pros/cons must not cite CashPilot's own service YAML as evidence."""
    current = _circular_catalog_sources()
    added = sorted(current - _CIRCULAR_CATALOG_SOURCE_BASELINE)
    assert not added, f"New circular catalog self-citations in rating evidence: {added}"
    stale = sorted(_CIRCULAR_CATALOG_SOURCE_BASELINE - current)
    assert not stale, f"Remove resolved entries from _CIRCULAR_CATALOG_SOURCE_BASELINE: {stale}"


def test_proxylite_catalog_uses_regional_methods_and_no_unverified_minimum():
    svc = catalog.get_service("proxylite")
    assert svc is not None
    assert svc["payment"]["methods"] == ["sberbank", "phone_top_up", "yoomoney", "belarusian_cards"]
    assert svc["payment"]["minimum_payout"] == ""
    assert svc["cashout"]["min_amount"] is None
    assert svc["referral"]["signup_url"] == "https://proxylite.ru/?r=KMUPRZIZ"
    assert svc["referral"]["code"] == "KMUPRZIZ"
    rating = svc["rating"]
    for bucket in ("pros", "cons"):
        for item in rating.get(bucket) or []:
            assert "$5" not in str(item.get("text") or "")
            assert "services/bandwidth/proxylite.yml" not in str(item.get("source") or "")


def test_proxylite_service_detail_template_renders_na_for_empty_minimum_and_frequency():
    svc = catalog.get_service("proxylite")
    assert svc is not None
    html = _render_service_detail_template(svc)
    assert "sberbank, phone_top_up, yoomoney, belarusian_cards" in html
    assert '<div class="detail-label">Minimum Payout</div>\n          <div class="detail-value">N/A</div>' in html
    assert (
        '<div class="detail-label">Payout Frequency</div>\n          <div class="detail-value">On request</div>' in html
    )

    blank_freq = {**svc, "payment": {**svc["payment"], "frequency": ""}}
    html_blank = _render_service_detail_template(blank_freq)
    assert (
        '<div class="detail-label">Payout Frequency</div>\n          <div class="detail-value">N/A</div>' in html_blank
    )


def test_proxylite_web_modal_renders_regional_methods_and_na_minimum():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    svc = catalog.get_service("proxylite")
    assert svc is not None
    out = subprocess.run(
        [node, *NODE_T, "-e", _DETAIL_HARNESS, str(APP_JS), json.dumps(svc)],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    facts = json.loads(out.stdout)
    assert "error" not in facts, facts
    assert facts["Payout"] == "sberbank, phone_top_up, yoomoney, belarusian_cards (min N/A)"
    assert facts["Paid"] == "On request"


def test_proxylite_guide_and_index_drop_unverified_five_dollar_minimum():
    guide = (ROOT / "docs" / "guides" / "proxylite.md").read_text(encoding="utf-8")
    assert "| Minimum payout | — |" in guide
    assert "$5" not in guide
    assert "https://proxylite.ru/?r=KMUPRZIZ" in guide
    index = (ROOT / "docs" / "guides" / "index.md").read_text(encoding="utf-8")
    assert "| [ProxyLite](proxylite.md) | — | Docker | — | active |" in index
