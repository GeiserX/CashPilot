"""The dashboard shows what a worker or a provider reports as plain text.

A status word, a stats figure, a copy number, a currency code: each comes from
outside the page and goes into its HTML. Each must read there exactly as it was
sent, once escaped, whatever characters it holds.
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
HARNESS = ROOT / "tests/render_matrix_harness.cjs"

ODD = '<b title="x">\'&'
ODD_TEXT = "&lt;b title=&quot;x&quot;&gt;&#39;&amp;"
# ODD reduced to its [A-Za-z0-9$._-] characters, as a currency unit is before it
# labels an amount.
ODD_CODE = "btitlex"


def _draw(tmp_path, call, args, api=None):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    cases = tmp_path / "cases.json"
    result = tmp_path / "out.json"
    cases.write_text(json.dumps({"cases": [{"name": "case", "call": call, "args": args, "api": api or {}}]}))
    out = subprocess.run(
        [node, *NODE_T, str(HARNESS), str(APP_JS), str(cases), str(result)],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    drawn = json.loads(result.read_text())["case"]
    assert "error" not in drawn, drawn
    return drawn["html"]


def _instance(**values):
    return {
        "node": "box",
        "worker_id": 1,
        "status": "running",
        "cpu": "1.00",
        "memory": "2.0 MB",
        "instance": 1,
        "container_name": "cashpilot-storj",
        "can_command": True,
        **values,
    }


def _service(details, **values):
    return {
        "slug": "storj",
        "name": "Storj",
        "container_status": "running",
        "instances": len(details),
        "instance_details": details,
        "cpu": "1.00",
        "memory": "2.0 MB",
        "balance": 1,
        "currency": "USD",
        **values,
    }


@pytest.mark.parametrize("field", ["container_status", "cpu", "memory"])
def test_a_service_row_shows_its_figures_as_text(tmp_path, field):
    html = _draw(tmp_path, "renderServiceRow", [_service([_instance()], **{field: ODD}), None])
    assert "<b title" not in html
    assert ODD_TEXT in html


@pytest.mark.parametrize("field", ["status", "cpu", "memory"])
def test_a_copy_row_shows_its_figures_as_text(tmp_path, field):
    html = _draw(tmp_path, "renderServiceRow", [_service([_instance(), _instance(instance=2, **{field: ODD})]), None])
    assert "<b title" not in html
    assert ODD_TEXT in html


def test_a_status_word_is_escaped_once_and_known_words_keep_their_label(tmp_path):
    html = _draw(tmp_path, "renderServiceRow", [_service([_instance()], container_status="a&b"), None])
    assert '<span class="status-dot a&amp;b"></span> A&amp;b</span>' in html
    html = _draw(tmp_path, "renderServiceRow", [_service([_instance()]), None])
    assert '<span class="badge badge-running"><span class="status-dot running"></span> Running</span>' in html


def test_a_copy_number_is_a_number_in_the_rows(tmp_path):
    html = _draw(tmp_path, "renderServiceRow", [_service([_instance(instance=ODD), _instance(instance=3)]), None])
    assert "<b title" not in html
    assert "box #1<" in html
    assert "box #3<" in html
    assert 'data-a3="3"' in html


def test_a_copy_number_is_a_number_in_the_service_detail(tmp_path):
    service = {"slug": "storj", "name": "Storj", "deployed": True, "docker": {"image": "x", "env": []}}
    worker = {
        "id": 1,
        "name": "box",
        "status": "online",
        "containers": [
            {"slug": "storj", "status": "running", "instance": ODD},
            {"slug": "storj", "status": "running", "instance": 2},
        ],
    }
    html = _draw(tmp_path, "renderServiceDetail", [service, [worker]])
    assert "<b title" not in html
    assert "box #1<" in html
    assert "box #2<" in html


@pytest.mark.parametrize("balance", [5, 0.5])
def test_a_currency_without_a_price_shows_as_text_in_the_row(tmp_path, balance):
    breakdown = {
        "balance": balance,
        "delta": 0.25,
        "signup_bonus": 0.1,
        "currency": ODD,
        "cashout": {"min_amount_comparable": 10, "eligible": False},
    }
    html = _draw(tmp_path, "renderServiceRow", [_service([_instance()]), breakdown])
    assert "<b title" not in html
    # Five amount units carry the code as plain text (the change, the balance,
    # the bonus and both ends of the payout bar); the label shows it once.
    assert html.count(ODD_CODE) == 5
    assert html.count(ODD_TEXT) == 1


def test_a_currency_without_a_price_shows_as_text_in_the_payout_window(tmp_path):
    entry = {
        "platform": "storj",
        "name": "Storj",
        "balance": 5,
        "currency": ODD,
        "cashout": {"min_amount_comparable": 10, "eligible": False},
    }
    html = _draw(tmp_path, "openClaimModal", ["storj"], {"/api/earnings/breakdown": [entry]})
    assert "<b title" not in html
    # Three amount units carry the code as plain text.
    assert html.count(ODD_CODE) == 3
    assert ODD_TEXT not in html


def test_the_currency_list_shows_each_code_as_text(tmp_path):
    rates = {"fiat": {"EUR": 0.9, ODD: 1}, "crypto_usd": {}}
    html = _draw(tmp_path, "populateCurrencyDropdown", [], {"/api/exchange-rates": rates})
    assert "<b title" not in html
    assert f'<option value="{ODD_TEXT}">{ODD_TEXT}</option>' in html
    assert '<option value="EUR">EUR</option>' in html


_HINT = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
const start = src.indexOf('  function sanitizeHint(html) {');
const code = src.slice(start, src.indexOf('\n  }\n', start) + 4);
// A stand-in for the page: a template parses the hint.
const node = (tag, attrs, text) => ({
  tagName: tag, textContent: text, attributes: Object.entries(attrs).map(([name, value]) => ({ name, value })),
  getAttribute: n => (n in attrs ? attrs[n] : null), setAttribute: (n, v) => (attrs[n] = v),
  removeAttribute: n => delete attrs[n], replaceWith: () => kept.splice(kept.indexOf(tag), 1),
});
const link = { href: 'https://example.com', target: '_blank', id: 'x' };
const kept = ['A', 'TABLE'];
const made = [];
const document = {
  createTextNode: text => text,
  createElement(tag) {
    made.push(tag);
    const found = { querySelectorAll: () => [node('A', link, 'site'), node('TABLE', {}, 'x')] };
    return tag === 'template' ? { content: found } : found;
  },
};
new Function('document', code + '; return sanitizeHint;')(document)('<a>site</a><table>x</table>');
console.log(JSON.stringify({ made, kept, link }));
"""


def test_a_hint_shows_only_its_allowed_tags():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run([node, "-e", _HINT, str(APP_JS)], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    assert json.loads(out.stdout) == {
        "made": ["template"],
        "kept": ["A"],
        "link": {"href": "https://example.com", "target": "_blank", "rel": "noopener noreferrer"},
    }
