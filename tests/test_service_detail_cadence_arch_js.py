"""F16: Details says how often a service pays and which CPUs its image runs on.

Honeygain's catalog entry has both facts: payment.frequency "On request"
(translated with the rest of the catalog text) and docker.platforms
linux/amd64, linux/arm64, linux/arm/v7. The Details dialog showed neither, so
"does this run on my Raspberry Pi, and when do I get paid" needed the guide.
Both now show beside Payout, and only when the catalog has them.

renderServiceDetail runs in node against the real app.js; every helper it
calls that is not the subject here draws nothing.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  function renderServiceDetail(');
if (from < 0) { console.log(JSON.stringify({ error: 'renderServiceDetail moved' })); process.exit(0); }
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4).trim();
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const known = { t: globalThis.t, escapeHtml: esc, categoryLabel: c => c, _isOwner: true, _canWrite: true, globalThis,
  JSON, Object, Array, String, Number, Math, Set, Map, Boolean, encodeURIComponent, undefined };
// Any other helper draws nothing: only the facts grid is under test.
const env = new Proxy(known, { has: () => true, get: (o, k) => (k in o ? o[k] : k === Symbol.unscopables ? undefined : () => '') });
const render = new Function('env', `with (env) { return (${body}); }`)(env);
const html = render(JSON.parse(process.argv[process.argv.length - 1]), []);
const facts = {};
for (const m of html.matchAll(/<div class="detail-label">([^<]*)<\/div>\s*<div class="detail-value">([^<]*)<\/div>/g)) facts[m[1]] = m[2];
console.log(JSON.stringify(facts));
"""


def _facts(svc: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(svc)],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


_HONEYGAIN = {
    "slug": "honeygain",
    "name": "Honeygain",
    "category": "bandwidth",
    "docker": {"image": "honeygain/honeygain:0.8.1", "platforms": ["linux/amd64", "linux/arm64", "linux/arm/v7"]},
    "payment": {"methods": ["paypal"], "minimum_payout": "$20", "frequency": "On request"},
}


def test_details_say_when_it_pays_and_which_cpus_it_runs_on():
    facts = _facts(_HONEYGAIN)
    assert facts["Paid"] == "On request"
    assert facts["CPU architectures"] == "linux/amd64, linux/arm64, linux/arm/v7"


def test_nothing_is_shown_for_a_fact_the_catalog_lacks():
    svc = {**_HONEYGAIN, "docker": None, "payment": {"methods": ["paypal"], "minimum_payout": "$20"}}
    facts = _facts(svc)
    assert "Paid" not in facts and "CPU architectures" not in facts
    assert "Payout" in facts
