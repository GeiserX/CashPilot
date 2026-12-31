"""Keep one outbound signup link per provider on every signup surface."""

from __future__ import annotations

import json
import shutil
import subprocess
from collections import defaultdict
from html import unescape
from html.parser import HTMLParser
from pathlib import Path
from unittest.mock import AsyncMock
from urllib.parse import urlsplit

import pytest
from fastapi import Request
from fastapi.testclient import TestClient

from app import catalog, deps, i18n
from app.main import app
from app.routers.auth import onboarding_signup_providers

ROOT = Path(__file__).resolve().parents[1]
RENDERERS = {
    "catalog": "renderCatalogCard",
    "setup wizard": "renderServiceSetupForm",
    "service detail modal": "renderServiceDetail",
}
# Execute the full frontend script and expose the production renderers in this
# VM only. The DOM stubs keep unrelated startup handlers from running.
JS_RENDER = r"""
const { readFileSync } = require('node:fs');
const { runInNewContext } = require('node:vm');
const services = JSON.parse(readFileSync(0, 'utf8'));
const names = JSON.parse(process.argv[1]);
const source = readFileSync('app/static/js/app.js', 'utf8');
const publicAPI = source.lastIndexOf('  return {');
const code = source.slice(0, publicAPI) + 'return {' + names.join(',') + '};\n})();\nCP;';
const messages = JSON.parse(readFileSync('app/i18n/en.json', 'utf8'));
const browser = {
  window: { _userRole: 'owner', CP_I18N: { lang: 'en', messages } },
  navigator: { language: 'en' },
  document: { readyState: 'loading', addEventListener() {} },
  MutationObserver: class { observe() {} },
};
runInNewContext(readFileSync('app/static/js/i18n.js', 'utf8'), browser);
browser.t = browser.window.t;
const renderers = runInNewContext(code, browser);
console.log(JSON.stringify(Object.fromEntries(names.map(name => [
  name,
  services.map(service => renderers[name](service, [])),
]))));
"""


class Links(HTMLParser):
    def __init__(self, html: str):
        super().__init__()
        self.by_provider: dict[str | None, list[str]] = defaultdict(list)
        self.divs: list[str | None] = []
        self.feed(html)

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        slug = self.divs[-1] if self.divs else None
        if tag == "div":
            if "onboarding-provider-row" in attrs.get("class", "").split():
                slug = attrs["data-slug"]
            self.divs.append(slug)
        if tag == "a" and "href" in attrs:
            self.by_provider[slug].append(attrs["href"])

    def handle_endtag(self, tag):
        if tag == "div":
            self.divs.pop()


def _signup(service):
    return (service.get("referral") or {}).get("signup_url") or service.get("website")


def _check_links(cases):
    failures = [
        f"{slug} expected {expected!r}, rendered {actual!r}" for slug, expected, actual in cases if actual != expected
    ]
    assert not failures, f"{len(failures)} providers have incorrect signup links:\n" + "\n".join(failures[:3])


def _provider_links(html, service):
    # CashPilot's own guides and rating links, and incident citations, are
    # informational links. Any other outbound anchor is a provider action.
    sources = {incident.get("source_url") for incident in service.get("incidents") or []}
    return [
        href
        for href in Links(html).by_provider[None]
        if urlsplit(href).netloc
        and not href.startswith(("https://geiserx.github.io/CashPilot/", "https://github.com/GeiserX/CashPilot"))
        and href not in sources
    ]


def test_onboarding_has_one_signup_link_per_provider(monkeypatch):
    monkeypatch.setattr("app.database.has_any_users", AsyncMock(return_value=False))
    response = TestClient(app).get("/onboarding", follow_redirects=False)
    assert response.status_code == 200
    rendered = Links(response.text).by_provider
    services = {service["slug"]: service for service in catalog.get_services()}
    slugs = {provider["slug"] for provider in onboarding_signup_providers()}
    assert slugs == rendered.keys() - {None}
    assert {bool((services[slug].get("referral") or {}).get("code")) for slug in slugs} == {True, False}
    _check_links((slug, [_signup(services[slug])], rendered[slug]) for slug in sorted(slugs))


def test_standalone_detail_has_one_signup_link_per_provider():
    template = deps.templates.env.get_template("service_detail.html")
    request = Request({"type": "http", "headers": []})
    services = [service for service in catalog.get_services() if _signup(service)]
    assert {bool((service.get("referral") or {}).get("code")) for service in services} == {True, False}
    _check_links(
        (
            service["slug"],
            [_signup(service)],
            _provider_links(template.render(request=request, service=service), service),
        )
        for service in services
    )


@pytest.fixture(scope="module")
def js_pages():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    services = [
        # in_use is what the API sends (app/main.py _eligibility): False here, so a
        # deployed row not yet in use (a node off its account) keeps its signup.
        # Unknown (None) shows no signup: tests/test_referral_render_matrix.py.
        dict(service, deployed=deployed, in_use=False, manual_only=not (service.get("docker") or {}).get("image"))
        for deployed in (False, True)
        for service in catalog.get_services()
        if _signup(service)
    ]
    assert {bool((service.get("referral") or {}).get("code")) for service in services} == {True, False}
    result = subprocess.run(
        [node, "-e", JS_RENDER, json.dumps(list(RENDERERS.values()))],
        cwd=ROOT,
        input=json.dumps(services),
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    return services, json.loads(result.stdout)


@pytest.mark.parametrize("surface", RENDERERS)
def test_javascript_surfaces_have_one_signup_link_per_provider(js_pages, surface):
    services, pages = js_pages
    cases = []
    for service, html in zip(services, pages[RENDERERS[surface]], strict=True):
        expected = [_signup(service)]
        if surface == "catalog" and (service["deployed"] or not service["manual_only"]):
            # Manage and Add are internal actions in those catalog rows.
            expected = []
        state = "deployed" if service["deployed"] else "undeployed"
        cases.append((f"{service['slug']} ({state})", expected, _provider_links(html, service)))
    _check_links(cases)


def test_catalog_discloses_referrals_below_the_grid(monkeypatch):
    monkeypatch.setattr("app.auth.get_current_user", lambda request: {"uid": 1, "u": "owner", "r": "owner"})
    monkeypatch.setattr("app.database.get_user_preferences", AsyncMock(return_value={}))
    response = TestClient(app).get("/catalog", headers={"Accept-Language": "en"})
    assert response.status_code == 200
    after_grid = response.text.split('id="catalog-grid"', 1)[1]
    assert f'<p class="referral-note">{i18n.source()["catalog.referral_note"]}</p>' in after_grid


def test_detail_discloses_the_referral_and_bonus_beside_signup(js_pages):
    services, pages = js_pages
    messages = i18n.source()
    for service, html in zip(services, pages["renderServiceDetail"], strict=True):
        ref = service.get("referral") or {}
        links = unescape(html.split('class="sd-links"', 1)[1].split("</div>", 1)[0])
        if not ref.get("code"):
            assert 'class="referral-note"' not in links, service["slug"]
            continue
        after_signup = links.split(f'href="{_signup(service)}"', 1)[1]
        bonus = (ref.get("bonus") or {}).get("referee")
        note = messages["app.ref.note_bonus_html"].format(bonus=bonus) if bonus else messages["app.ref.note"]
        # The note carries data-signup so a deploy that makes the service in use drops it with the link.
        assert f'<p class="referral-note" data-signup="{service["slug"]}">{note}</p>' in after_signup, service["slug"]
        assert "N/A" not in after_signup, service["slug"]


def test_manual_codes_can_be_copied_from_visit_and_detail(js_pages):
    services, pages = js_pages
    messages = i18n.source()
    checked = set()
    for service, row, detail in zip(services, pages["renderCatalogCard"], pages["renderServiceDetail"], strict=True):
        ref = service.get("referral") or {}
        code = ref.get("code_entry")
        if not code:
            continue
        args = {"name": service["name"], "code": code}
        instruction = messages["app.ref.type_code_html"].format(**args)
        label = messages["app.ref.copy_label"].format(**args)
        assert instruction in unescape(detail), service["slug"]
        for surface, html in [("catalog", row), ("detail", detail)]:
            if surface == "catalog" and (service["deployed"] or not service["manual_only"]):
                continue
            after_link = unescape(html).split(f'href="{_signup(service)}"', 1)[1]
            button = after_link.split("</button>", 1)[0]
            assert f'data-action="copyText" data-a1="{code}"' in button, service["slug"]
            assert f'aria-label="{label}"' in button, service["slug"]
            checked.add((surface, service["slug"]))
    assert {("catalog", "dawn"), ("detail", "dawn")} <= checked


def test_network_advice_is_only_for_a_service_that_runs_in_docker(js_pages):
    """The provider's own words about third-party traffic stay on the card in both cases."""
    services, pages = js_pages
    heading = i18n.source()["disclosure.field.third_party_traffic"]
    seen = set()
    for service, html in zip(services, pages["renderServiceDetail"], strict=True):
        image = not service["manual_only"]
        assert ("data-no-image" in html) != image, service["slug"]
        assert (f'<h4 class="sd-h">{heading}</h4>' in html) != image, service["slug"]
        words = (service.get("disclosure") or {}).get("third_party_traffic")
        if words and not image:
            assert words in unescape(html), service["slug"]
            seen.add(service["slug"])
    assert "grass" in seen


def test_earnings_are_promised_only_where_a_reader_exists():
    """has_collector is what /api/services/available sends."""
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    services = [
        dict(catalog.get_service(slug), deployed=False, manual_only=True, has_collector=reader)
        for slug, reader in (("salad", True), ("vast-ai", False))
    ]
    # The two texts promise tracking in different words.
    promises = {
        "renderWizardServiceCard": "earnings tracking available",
        "renderServiceSetupForm": "will track your earnings",
    }
    result = subprocess.run(
        [node, "-e", JS_RENDER, json.dumps(list(promises))],
        cwd=ROOT,
        input=json.dumps(services),
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    pages = json.loads(result.stdout)
    for name, promise in promises.items():
        salad, vast = pages[name]
        assert promise in salad and "provider's dashboard" not in salad, name
        assert promise not in vast and "provider's dashboard" in vast, name


def test_credential_hints_never_pair_a_referral_link_with_another_link():
    # The credential modal and Settings > Earnings collection render
    # collector.credential_hint as HTML (sanitizeHint keeps its <a> tags), so a
    # hint holding the referral link beside a login or dashboard link offers two
    # ways to sign up. Check the English and every stored translation, stale or not.
    referral = {
        service["slug"]: service["referral"]
        for service in catalog.get_services()
        if (service.get("referral") or {}).get("code")
    }
    hints = [
        (service["slug"], "en", service["collector"]["credential_hint"])
        for service in catalog.get_services()
        if service["slug"] in referral and (service.get("collector") or {}).get("credential_hint")
    ]
    assert hints
    for locale in catalog.LOCALES:
        if locale == catalog.SOURCE_LOCALE:
            continue
        for slug in referral:
            entry = catalog._i18n_table(locale).get(f"{slug}.collector.credential_hint")
            if entry:
                hints.append((slug, locale, entry[0]))
    assert {locale for _, locale, _ in hints} == set(catalog.LOCALES)
    failures = []
    for slug, locale, hint in hints:
        links = [href for hrefs in Links(hint).by_provider.values() for href in hrefs]
        code, signup = str(referral[slug]["code"]), referral[slug].get("signup_url") or ""
        paid = [href for href in links if code in href or (signup and href.rstrip("/") == signup.rstrip("/"))]
        if paid and len(links) > len(paid):
            failures.append(f"{slug} ({locale}): {links}")
    assert not failures, f"{len(failures)} hints pair a referral link with another link:\n" + "\n".join(failures[:5])


def test_deploy_card_fee_source_is_never_a_plain_link_to_a_referral_provider():
    # The deploy risk card links mining.dev_fee_source. For Kryptex Pearl and
    # Quantus that source is a pool.kryptex.com page, a second way to sign up
    # beside the referral link, so mining_facts must leave it out there.
    checked = []
    for service in catalog.get_services():
        referral = service.get("referral") or {}
        source = (service.get("mining") or {}).get("dev_fee_source")
        if not (referral.get("code") and source):
            continue
        own = {
            catalog._registrable_domain(referral.get("signup_url")),
            catalog._registrable_domain(service.get("website")),
        }
        own_source = catalog._registrable_domain(source) in own - {None}
        checked.append((service["slug"], own_source))
        facts = catalog.mining_facts(service)
        assert facts is not None
        if own_source:
            assert "dev_fee_source" not in facts, service["slug"]
        else:
            assert facts["dev_fee_source"] == source, service["slug"]
    assert {own for _, own in checked} == {True, False}
