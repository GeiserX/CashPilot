"""F97: the IP rating opens its explanation on a tap, not only on hover.

The badge ("Datacenter · poor") kept its explanation (score, reasons, network)
in a title attribute only. A phone has no hover, so a tap highlighted the badge
and showed nothing. The badge is now the summary of a disclosure: a tap, a
click or Enter opens the same lines under it. The title stays for a mouse.

CPIpScore.badge runs in node against the real ip_quality.js.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
IPQ_JS = ROOT / "app/static/js/ip_quality.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
globalThis.document = undefined;
new Function(src)();
const { badge, title } = globalThis.CPIpScore;
const score = { state: 'ok', verdict: 'poor', score: 27, ip_type: 'hosting', reasons: ['hosting_list'],
  asn: { number: 64501, name: '<b>Example</b> DC', country: 'DE' }, sources: [] };
console.log(JSON.stringify({ html: badge(score), title: title(score) }));
"""


@pytest.fixture(scope="module")
def drawn() -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run([node, *NODE_T, "-e", _HARNESS, str(IPQ_JS)], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_the_badge_is_a_disclosure_summary(drawn):
    html = drawn["html"]
    assert html.startswith('<details class="ipq-disc">')
    assert '<summary class="flag ipq flag-warn"' in html
    assert ">Datacenter · poor</summary>" in html


def test_the_explanation_is_in_the_page_not_only_in_the_title(drawn):
    html = drawn["html"]
    why = html.split('<div class="ipq-why">', 1)[1].split("</div>", 1)[0]
    assert why.startswith("IP quality 27/100")
    # Escaped like the title: a network name from a public list is text.
    assert "&lt;b&gt;Example&lt;/b&gt;" in why and "<b>" not in html


def test_the_explanation_keeps_its_lines():
    css = (ROOT / "app/static/css/style.css").read_text(encoding="utf-8")
    assert ".ipq-why {" in css and "white-space: pre-line" in css.split(".ipq-why {", 1)[1].split("}", 1)[0]
