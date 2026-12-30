"""Values from outside the owner's own files show on the page as plain text.

A currency code, a reported slug or doc link, a catalog field: each goes into
the page as text, so it reads exactly as it came.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"
FLEET = ROOT / "app/templates/fleet.html"
HARNESS = ROOT / "tests/render_matrix_harness.cjs"

ODD = '<b title="x">\'&'
ODD_TEXT = "&lt;b title=&quot;x&quot;&gt;&#39;&amp;"


def _node():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    return node


def _draw(tmp_path, call, args, api=None):
    node = _node()
    cases = tmp_path / "cases.json"
    result = tmp_path / "out.json"
    cases.write_text(json.dumps({"cases": [{"name": "c", "call": call, "args": args, "api": api or {}}]}))
    out = subprocess.run(
        [node, *NODE_T, str(HARNESS), str(APP_JS), str(cases), str(result)],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    drawn = json.loads(result.read_text())["c"]
    assert "error" not in drawn, drawn
    return drawn["html"]


# ---- 1. formatCurrency() fallback for a code Intl rejects ----


def _run_format_currency(display_currency, fiat):
    """Run app.js formatCurrency() in isolation with controlled module state."""
    node = _node()
    src = APP_JS.read_text()
    start = src.index("  function formatCurrency(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const _displayCurrency = " + json.dumps(display_currency) + ", _exchangeRates = " + json.dumps(fiat) + ";\n"
        "const formatAmount = (a) => String(a);\n" + code + "\n"
        "console.log(JSON.stringify(formatCurrency(5, undefined, 2)));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_a_rejected_currency_code_comes_back_without_html():
    # A rate exists for the code, so formatCurrency labels with it and Intl
    # rejects it, taking the fallback. The returned string is plain text, as
    # fleet.html money() draws it.
    text = _run_format_currency(ODD, {"fiat": {ODD: 2}})
    assert "<" not in text and ">" not in text and '"' not in text and "&" not in text
    assert text.endswith("btitlex")  # the code shows only its plain-text characters


def test_a_known_currency_still_formats():
    text = _run_format_currency("EUR", {"fiat": {"EUR": 0.9}})
    assert "EUR" in text or "\u20ac" in text  # code or € sign


def _run_format_currency_native(native):
    """formatCurrency() for a reading whose own currency has no rate: the
    unknown-token early return."""
    node = _node()
    src = APP_JS.read_text()
    start = src.index("  function formatCurrency(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const _displayCurrency = 'USD', _exchangeRates = { crypto_usd: {}, fiat: {} };\n"
        "const formatAmount = (a) => String(a);\n" + code + "\n"
        "console.log(JSON.stringify(formatCurrency(5, " + json.dumps(native) + ", 2)));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_a_reading_currency_with_no_rate_comes_back_without_html():
    # The reading's own currency may be any string. With no rate it takes the
    # unknown-token early return, which shows the code as plain text.
    text = _run_format_currency_native(ODD)
    assert "<" not in text and ">" not in text and '"' not in text and "&" not in text
    assert text.endswith("btitlex")


def test_a_reading_currency_with_no_rate_still_shows_the_code():
    text = _run_format_currency_native("XMR")
    assert text.endswith("XMR")  # a legit token is shown unchanged


# ---- 2. Slugs and env keys in the catalog and the setup form ----


def _catalog_svc(**values):
    return {
        "slug": "storj",
        "name": "Storj",
        "category": "storage",
        "short_description": "d",
        "platforms": ["docker"],
        "docker": {"image": "x", "env": []},
        **values,
    }


def test_a_catalog_card_shows_its_slug_as_text(tmp_path):
    html = _draw(tmp_path, "renderCatalogCard", [_catalog_svc(slug=ODD)])
    assert "<b title" not in html
    assert ODD_TEXT in html


def test_a_setup_form_shows_an_env_key_as_text(tmp_path):
    svc = _catalog_svc(slug="storj", manual_only=True, docker={"image": "x", "env": [{"key": ODD, "label": "L"}]})
    html = _draw(tmp_path, "renderServiceSetupForm", [svc, []])
    assert "<b title" not in html
    assert ODD_TEXT in html


def test_a_service_detail_shows_the_payout_method_as_text(tmp_path):
    svc = {
        "slug": "storj",
        "name": "Storj",
        "deployed": True,
        "docker": {"image": "x", "env": []},
        "payout_verified": {"method": ODD, "quarter": "Q1"},
    }
    html = _draw(tmp_path, "renderServiceDetail", [svc, []])
    assert "<b title" not in html
    assert ODD_TEXT in html


def test_a_collector_shows_its_slug_as_text(tmp_path):
    col = {"slug": ODD, "name": "Storj", "fields": []}
    html = _draw(tmp_path, "collectorHtml", [col, {}, "none"])
    assert "<b title" not in html
    assert ODD_TEXT in html


# ---- 3. renderIsolation only links an https doc ----


def _run_render_isolation(findings):
    node = _node()
    src = FLEET.read_text()
    start = src.index("  function renderIsolation(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const esc = s => String(s).replace(/[&<>\"']/g, c => "
        "({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}[c]));\n"
        "const t = () => 'how';\n" + code + "\n"
        "console.log(JSON.stringify(renderIsolation({findings: " + json.dumps(findings) + "})));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


@pytest.mark.parametrize("url", ["app:open", "ftp://example.org/x", "//example.org/x"])
def test_a_non_https_doc_link_is_dropped(url):
    html = _run_render_isolation([{"detail": "finding", "docs": url}])
    assert url not in html
    assert "<a " not in html  # no link at all for a non-https address


def test_an_https_doc_is_still_linked():
    html = _run_render_isolation([{"detail": "finding", "docs": "https://example.com/x"}])
    assert 'href="https://example.com/x"' in html


# ---- 4. A stored container row shows as plain text ----


def test_a_stored_worker_row_shows_as_plain_text(tmp_path):
    # The server may hold a container row whose fields carry any characters.
    # The page shows them as plain text.
    svc = {"slug": "storj", "name": "Storj", "deployed": True, "docker": {"image": "x", "env": []}}
    worker = {
        "id": 1,
        "name": "box",
        "status": "online",
        "containers": [
            {"slug": "storj", "status": ODD, "tunnel_status": ODD, "instance": 1, "net_tx_24h": ODD, "net_rx_24h": ODD}
        ],
    }
    html = _draw(tmp_path, "renderServiceDetail", [svc, [worker]])
    assert "<b title" not in html


# ---- 5. Platforms, the estimate unit and the device link ----


def test_a_setup_form_shows_platforms_as_text(tmp_path):
    svc = {
        "slug": "storj",
        "name": "Storj",
        "category": "storage",
        "short_description": "d",
        "platforms": [ODD],
        "manual_only": True,
        "docker": {"image": "", "env": []},
    }
    html = _draw(tmp_path, "renderServiceSetupForm", [svc, []])
    assert "<b title" not in html


def test_a_service_detail_shows_the_estimate_unit_as_text(tmp_path):
    # The detail draws svc.earnings.per into #sd-estimate as plain text.
    svc = {
        "slug": "storj",
        "name": "Storj",
        "deployed": True,
        "docker": {"image": "x", "env": []},
        "earnings": {"monthly_low": 1, "monthly_high": 2, "per": ODD},
    }
    html = _draw(tmp_path, "renderServiceDetail", [svc, []])
    assert "<b title" not in html


def test_the_device_link_id_is_escaped():
    node = _node()
    src = APP_JS.read_text()
    start = src.index("  function _showDeviceLink(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const escapeHtml = s => String(s).replace(/[&<>\"']/g, c => "
        "({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}[c]));\n"
        "const t = () => 'x'; const webLink = u => u || '';\n"
        "const _deviceLinkUrls = new Map();\n"
        "let drawn = '';\n"
        "const document = { getElementById: () => ({ remove() {} }) };\n"
        "const statusEl = { parentElement: { insertAdjacentHTML: (_p, h) => { drawn += h; } } };\n" + code + "\n"
        "_showDeviceLink(" + json.dumps(ODD) + ", statusEl, [{id: '1', registered: false, steps: 's', url: ''}]);\n"
        "console.log(JSON.stringify(drawn));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    drawn = json.loads(out.stdout)
    assert 'id="device-link-<b' not in drawn
    assert "device-link-&lt;b" in drawn


# ---- 6. Links open a web page ----


def _catalog_links(url):
    return {
        "website": url,
        "referral": {"signup_url": url},
        "cashout": {"dashboard_url": url, "method": "auto"},
    }


def _link_surfaces(tmp_path, url):
    manual_svc = _catalog_svc(manual_only=True, **{**_catalog_links(url), "docker": {"image": "", "env": []}})
    mining_svc = _catalog_svc(
        category="mining", manual_only=True, **{**_catalog_links(url), "docker": {"image": "", "env": []}}
    )
    docker_svc = _catalog_svc(**_catalog_links(url))
    detail_svc = {
        "slug": "storj",
        "name": "Storj",
        "deployed": True,
        "docker": {"image": "x", "env": []},
        "rating_result": {
            "rated": True,
            "grade": "B",
            "summary": "s",
            "pros": [{"text": "p", "source": url, "checked_on": "2026-11-01"}],
            "top_cons": [],
        },
        **_catalog_links(url),
    }
    row_svc = {"slug": "storj", "name": "Storj", "container_status": "running", **_catalog_links(url)}
    obl_item = {
        "slug": "storj",
        "rule": "claim-it",
        "name": "Storj",
        "title": "Claim",
        "loss": "Expires",
        "action": "claim",
        "url": url,
        "source": url,
        "checked": "2026-11-01",
    }
    claim_api = {
        "/api/earnings/breakdown": [
            {
                "platform": "storj",
                "name": "Storj",
                "balance": 5,
                "currency": "USD",
                "cashout": {"method": "auto", "dashboard_url": url},
            }
        ]
    }
    claim_eligible_api = {
        "/api/earnings/breakdown": [
            {
                "platform": "storj",
                "name": "Storj",
                "balance": 10,
                "currency": "USD",
                "cashout": {"method": "redirect", "eligible": True, "min_amount_comparable": 5, "dashboard_url": url},
            }
        ]
    }
    claim_unknown_api = {
        "/api/earnings/breakdown": [
            {
                "platform": "storj",
                "name": "Storj",
                "balance": 10,
                "currency": "USD",
                "cashout": {"method": "redirect", "eligible": None, "dashboard_url": url},
            }
        ]
    }
    bell_api = {
        "/api/credentials/health": [],
        "/api/collector-alerts": {
            "collected": True,
            "alerts": [
                {
                    "kind": "reminder",
                    "category": "deadline",
                    "platform": "Storj",
                    "error": "Claim soon",
                    "slug": "storj",
                    "rule": "claim-it",
                    "occurrence": "2027-01-22",
                    "url": url,
                },
                {
                    "kind": "reminder",
                    "category": "tax_export",
                    "platform": "Taxes",
                    "error": "Download export",
                    "url": "/payouts#income-export-title",
                    "doc": url,
                },
            ],
        },
    }
    return {
        "catalog": _draw(tmp_path, "renderCatalogCard", [manual_svc]),
        "setup_docker": _draw(tmp_path, "renderServiceSetupForm", [docker_svc, []]),
        "setup_manual": _draw(tmp_path, "renderServiceSetupForm", [manual_svc, []]),
        "setup_mining": _draw(tmp_path, "renderServiceSetupForm", [mining_svc, []]),
        "detail": _draw(tmp_path, "renderServiceDetail", [detail_svc, []]),
        "row": _draw(tmp_path, "renderServiceRow", [row_svc, None]),
        "claim_auto": _draw(tmp_path, "openClaimModal", ["storj"], api=claim_api),
        "claim_eligible": _draw(tmp_path, "openClaimModal", ["storj"], api=claim_eligible_api),
        "claim_unknown": _draw(tmp_path, "openClaimModal", ["storj"], api=claim_unknown_api),
        "obligation": _draw(tmp_path, "obligationRow", [obl_item]),
        "device_link": _draw(
            tmp_path, "_showDeviceLink", ["storj", None, [{"id": "d1", "registered": False, "steps": "s", "url": url}]]
        ),
        "bell": _draw(tmp_path, "loadCollectorAlerts", [], api=bell_api),
    }


@pytest.mark.parametrize("url", ["app:open", "ftp://example.org/x", "//example.org/x"])
def test_a_link_that_is_not_a_web_address_is_left_out(tmp_path, url):
    surfaces = _link_surfaces(tmp_path, url)
    for name, html in surfaces.items():
        assert url.lower() not in html.lower(), f"{name} rendered {url!r}"
        assert 'href="#"' not in html, f"{name} fell back to #"
        assert 'href=""' not in html, f"{name} emitted an empty href"
    assert "<a " not in surfaces["row"]
    assert "<a " not in surfaces["claim_auto"]
    assert "<a " not in surfaces["claim_eligible"]
    assert "<a " not in surfaces["claim_unknown"]
    assert "<a " not in surfaces["obligation"]
    assert "<a " not in surfaces["device_link"]
    # Internal app routes stay intact.
    assert 'href="/payouts#income-export-title"' in surfaces["bell"]
    assert "/settings#collector-storj" in surfaces["setup_mining"]


def test_a_web_address_still_renders_its_button(tmp_path):
    url = "https://example.com/x"
    surfaces = _link_surfaces(tmp_path, url)
    for name, html in surfaces.items():
        assert f'href="{url}"' in html, f"{name} dropped valid web address {url!r}"


# ---- 7. Dollar-prefixed and longer currency codes ----


def test_a_dollar_prefixed_unpriced_currency_shows_once_with_no_price(tmp_path):
    assert _run_format_currency_native("$GRASS").endswith(" $GRASS")
    assert _run_format_currency_native("LONGTOKENNAME1234").endswith(" LONGTOKENNAME1234")
    assert _run_format_currency("$GRASS", {"fiat": {"$GRASS": 2}}).endswith(" $GRASS")
    svc = {
        "slug": "grass",
        "name": "Grass",
        "container_status": "running",
        "balance": 12,
        "currency": "$GRASS",
    }
    html = _draw(tmp_path, "renderServiceRow", [svc, None])
    assert html.count("$GRASS") == 1, html
    assert "no price, shown as is" in html, html
