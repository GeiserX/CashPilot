"""An account in use opens its dashboard, or nothing, on both sides.

A referral provider's website and signup_url are its referral link, which is
for someone with no account yet. The dashboard row's name link (app.js
dashboardLink()) and the reminders' Open button (obligations.account_url()) read
only cashout.dashboard_url. This holds the two rules to the same answer on
every catalog entry, so neither can start falling back to the website alone.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from app import catalog, obligations

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
function lift(name) {
  const i = src.indexOf(`  function ${name}(`);
  if (i < 0) throw new Error(`${name} is not in app.js`);
  return src.slice(i, src.indexOf('\n  }\n', i) + 4);
}
const body = ['hasReferral', 'webLink', 'accountLink', 'dashboardLink'].map(lift).join('\n');
const dashboardLink = new Function(`${body}\nreturn dashboardLink;`)();
const services = JSON.parse(fs.readFileSync(0, 'utf8'));
// Every row on the dashboard is a service in use.
process.stdout.write(JSON.stringify(services.map(s => dashboardLink({ ...s, in_use: true }))));
"""

REFERRAL = "https://seller.example/?ref=CODE"
PLANTED = [
    {"slug": "ref-no-dash", "website": REFERRAL, "referral": {"signup_url": REFERRAL, "code": "CODE"}, "cashout": {}},
    {"slug": "no-cashout", "website": REFERRAL, "referral": {"signup_url": REFERRAL, "code": "CODE"}},
    {"slug": "dash", "website": REFERRAL, "cashout": {"dashboard_url": "https://seller.example/account"}},
]


def _js(services: list[dict]) -> list[str]:
    node = shutil.which("node")
    if node is None:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(APP_JS)],
        input=json.dumps(services),
        capture_output=True,
        text=True,
        check=True,
        timeout=60,
    )
    return json.loads(out.stdout)


def test_the_planted_cases_give_the_dashboard_or_nothing():
    expected = ["", "", "https://seller.example/account"]
    assert [obligations.account_url(svc) for svc in PLANTED] == expected
    assert _js(PLANTED) == expected


def test_app_js_and_the_reminders_agree_on_every_catalog_entry():
    services = catalog.get_services()
    assert len(services) > 50
    python = [obligations.account_url(svc) for svc in services]
    assert _js(services) == python
    for svc, url in zip(services, python, strict=True):
        assert url == ((svc.get("cashout") or {}).get("dashboard_url") or ""), svc["slug"]
