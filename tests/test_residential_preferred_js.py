"""A service that also pays on a VPS prefers a home IP; the screens must not say it needs one.

IdlePay and Earn.fm set both residential_ip and vps_ip. The guides, the guide
index and preflight already treat a VPS as allowed for them. The catalog's Needs
column and the setup wizard's badge still said "residential IP" as for any
residential-only service, so a VPS user read them as "not for me".

Both expressions run in node, cut from app.js, with the real catalog as input.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest
from jinja2 import Environment, FileSystemLoader

from app import catalog
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const services = JSON.parse(process.argv[process.argv.length - 1]);
const from = src.indexOf('    const needs = [];');
const to = src.indexOf('    if (svc.requirements && svc.requirements.gpu)', from);
const badge = src.split('\n').filter(l => l.includes('badge badge-residential'));
if (from < 0 || to <= from || badge.length !== 1) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }
const needsOf = new Function('svc', `${src.slice(from, to)}; return needs;`);
const expr = badge[0].trim();
const badgeOf = new Function('svc', `return ${expr.slice(2, -1)};`);
const out = {};
for (const svc of services) out[svc.slug] = { needs: needsOf(svc), badge: badgeOf(svc) };
console.log(JSON.stringify(out));
"""


def _rendered() -> dict[str, dict]:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    services = [
        {"slug": s["slug"], "requirements": s.get("requirements") or {}}
        for s in catalog.get_services()
        if (s.get("requirements") or {}).get("residential_ip")
    ]
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(services)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_a_service_that_also_pays_on_a_vps_says_a_home_ip_is_preferred():
    result = _rendered()
    both = {
        s["slug"]
        for s in catalog.get_services()
        if (s.get("requirements") or {}).get("residential_ip") is True
        and (s.get("requirements") or {}).get("vps_ip") is True
    }
    assert {"idlepay", "earnfm"} <= both
    for slug, shown in result.items():
        if slug in both:
            assert shown["needs"] == ["residential IP preferred"], slug
            assert ">Residential IP preferred<" in shown["badge"], slug
        else:
            assert shown["needs"] == ["residential IP"], slug
            assert ">Residential IP<" in shown["badge"], slug


@pytest.mark.parametrize(
    ("requirements", "label", "value"),
    [
        ({"residential_ip": True, "vps_ip": True}, "Residential IP", "Preferred"),
        ({"residential_ip": True, "vps_ip": False}, "Residential IP Required", "Yes"),
        ({"residential_ip": True}, "Residential IP Required", "Yes"),
    ],
)
def test_the_service_detail_template_says_the_same(requirements, label, value):
    env = Environment(loader=FileSystemLoader(str(ROOT / "app/templates")))
    source = env.loader.get_source(env, "service_detail.html")[0]
    start = source.index("{# A service that also pays on a VPS")
    end = source.index("</div>\n        </div>", start)
    html = env.from_string(source[start:end]).render(service={"requirements": requirements})
    assert f'<div class="detail-label">{label}</div>' in html
    assert f'<span class="badge badge-residential">{value}</span>' in html
