"""Catalog, worker and rate values show on the page as plain text.

A code, a slug, an env key, a platform or a payout method can hold any
character. The page shows it as text and keeps its own layout.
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


# ---- 1. formatCurrency() with a code that Intl does not know ----


def _run_format_currency(display_currency, fiat):
    """Run app.js formatCurrency() in isolation with controlled module state."""
    node = _node()
    src = APP_JS.read_text()
    start = src.index("  function formatCurrency(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        f"const _displayCurrency = {json.dumps(display_currency)}, _exchangeRates = {json.dumps(fiat)};\n"
        "const formatAmount = (a) => String(a);\n"
        f"{code}\n"
        "console.log(JSON.stringify(formatCurrency(5, undefined, 2)));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_an_unknown_currency_code_comes_back_as_plain_text():
    # A rate exists for the code, but Intl does not know it, so the amount is
    # written with the code itself.
    text = _run_format_currency(ODD, {"fiat": {ODD: 2}})
    assert "<" not in text and ">" not in text and '"' not in text and "&" not in text
    assert text.endswith("btitlex")  # the letters of the code


def test_a_known_currency_still_formats():
    text = _run_format_currency("EUR", {"fiat": {"EUR": 0.9}})
    assert "EUR" in text or "\u20ac" in text  # code or € sign


def _run_format_currency_native(native):
    """formatCurrency() for a reading whose own currency has no rate."""
    node = _node()
    src = APP_JS.read_text()
    start = src.index("  function formatCurrency(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const _displayCurrency = 'USD', _exchangeRates = { crypto_usd: {}, fiat: {} };\n"
        "const formatAmount = (a) => String(a);\n"
        f"{code}\n"
        f"console.log(JSON.stringify(formatCurrency(5, {json.dumps(native)}, 2)));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_a_reading_currency_with_no_rate_comes_back_as_plain_text():
    text = _run_format_currency_native(ODD)
    assert "<" not in text and ">" not in text and '"' not in text and "&" not in text
    assert text.endswith("btitlex")


def test_a_reading_currency_with_no_rate_still_shows_the_code():
    text = _run_format_currency_native("XMR")
    assert text.endswith("XMR")  # a normal code is shown unchanged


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


# ---- 3. The isolation check links https pages only ----


def _run_render_isolation(findings):
    node = _node()
    src = FLEET.read_text()
    start = src.index("  function renderIsolation(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const esc = s => String(s).replace(/[&<>\"']/g, c => "
        "({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}[c]));\n"
        "const t = () => 'how';\n"
        f"{code}\n"
        f"console.log(JSON.stringify(renderIsolation({{findings: {json.dumps(findings)}}})));\n"
    )
    out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_a_non_https_doc_link_is_dropped():
    html = _run_render_isolation([{"detail": "finding", "docs": "app:open"}])
    assert "app:open" not in html
    assert "<a " not in html  # no link at all for a non-https address


def test_an_https_doc_is_still_linked():
    html = _run_render_isolation([{"detail": "finding", "docs": "https://example.com/x"}])
    assert 'href="https://example.com/x"' in html


# ---- 4. A stored container row shows as text ----


def test_a_stored_container_row_shows_as_text(tmp_path):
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
    svc = {
        "slug": "storj",
        "name": "Storj",
        "deployed": True,
        "docker": {"image": "x", "env": []},
        "earnings": {"monthly_low": 1, "monthly_high": 2, "per": ODD},
    }
    html = _draw(tmp_path, "renderServiceDetail", [svc, []])
    assert "<b title" not in html


def test_the_device_link_id_shows_as_text():
    node = _node()
    src = APP_JS.read_text()
    start = src.index("  function _showDeviceLink(")
    code = src[start : src.index("\n  }\n", start) + 4]
    snippet = (
        "const escapeHtml = s => String(s).replace(/[&<>\"']/g, c => "
        "({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}[c]));\n"
        "const t = () => 'x'; const webLink = u => u || ''; const accountLink = (_a, u) => webLink(u);\n"
        "const _deviceLinkUrls = new Map();\n"
        "let drawn = '';\n"
        "const document = { getElementById: () => ({ remove() {} }) };\n"
        "const statusEl = { parentElement: { insertAdjacentHTML: (_p, h) => { drawn += h; } } };\n"
        f"{code}\n"
        f"_showDeviceLink({json.dumps(ODD)}, statusEl, [{{id: '1', registered: false, steps: 's', url: ''}}]);\n"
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


@pytest.mark.parametrize(
    "url", ["app:open", " App:open", "ftp://example.org/x", "mailto:a@example.org", "//example.org/x"]
)
def test_a_link_that_is_not_a_web_address_is_left_out(tmp_path, url):
    svc = _catalog_svc(manual_only=True, **{**_catalog_links(url), "docker": {"image": "", "env": []}})
    detail = {"slug": "storj", "name": "Storj", "deployed": True, "docker": {"image": "x", "env": []}}
    drawn = _draw(tmp_path, "renderCatalogCard", [svc])
    drawn += _draw(tmp_path, "renderServiceDetail", [{**detail, **_catalog_links(url)}, []])
    drawn += _draw(tmp_path, "renderServiceSetupForm", [{**detail, "category": "storage", **_catalog_links(url)}, []])
    assert url.strip().lower() not in drawn.lower()
    assert 'href=""' not in drawn


def test_a_reminder_without_a_web_address_has_no_open_button(tmp_path):
    for url, shown in (("https://example.org/a", 1), ("app:open", 0), ("//example.org/x", 0)):
        node = _node()
        src = APP_JS.read_text()
        lift = "\n".join(
            src[(start := src.index(f"  function {name}(")) : src.index("\n  }\n", start) + 4]
            for name in ("hasReferral", "webLink", "accountLink", "_showDeviceLink")
        )
        snippet = (
            "const escapeHtml = s => String(s), t = () => 'x', _deviceLinkUrls = new Map();\n"
            "const document = { getElementById: () => null };\n"
            f"{lift}\nlet out = '';\n"
            "const row = { insertAdjacentHTML: (_p, h) => { out += h; }, parentElement: { insertAdjacentHTML: (_p, h) => { out += h; } } };\n"
            f"_showDeviceLink('storj', row, [{{ id: 'a', registered: false, url: {json.dumps(url)} }}]);\n"
            "console.log(JSON.stringify(out));\n"
        )
        out = subprocess.run([node, "-e", snippet], capture_output=True, text=True, timeout=30)
        assert out.returncode == 0, out.stderr[-2000:]
        assert json.loads(out.stdout).count("data-device-link") == shown, url


def test_a_web_address_still_shows(tmp_path):
    for url in ("https://example.org/a", "http://192.168.1.9:8080/"):
        svc = _catalog_svc(manual_only=True, **{**_catalog_links(url), "docker": {"image": "", "env": []}})
        assert f'href="{url}"' in _draw(tmp_path, "renderCatalogCard", [svc])


def test_a_code_that_the_server_accepts_shows_in_full():
    for code in ("$MYST", "LONGTOKENNAME1234"):
        assert _run_format_currency_native(code).endswith(" " + code)
