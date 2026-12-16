"""F14: a box that earned nothing is red only when it is known to lose money.

With no electricity price saved, Fleet said "local earned 0.00 last month.
Without your electricity price CashPilotClub cannot say whether that covers
the electricity" in the failure colour, because any zero gross was coloured
as a loss. That sentence asks for a price; it is no failure. Red stays for a
losing verdict, and for "earned nothing measurable", which the API says only
once the draw is measured (and the break-even price is then set).

loadFleetEconomics runs in node against the real fleet.html.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

FLEET = Path(__file__).resolve().parent.parent / "app/templates/fleet.html"

_HARNESS = r"""
const html = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const machine = JSON.parse(process.argv[process.argv.length - 1]);
const from = html.indexOf('  // Running costs: per machine,');
const to = html.indexOf('  // How many workers share each display name.');
if (from < 0 || to < from) { console.log(JSON.stringify({ error: 'running costs code moved' })); process.exit(0); }
let markup = '';
const card = { style: {} };
const body = { querySelectorAll: () => [], addEventListener() {}, set innerHTML(v) { markup = v; }, get innerHTML() { return markup; } };
const document = { getElementById: id => ({ 'fleet-economics-card': card, 'fleet-economics-body': body }[id] || null) };
const api = async path => path === '/api/fleet/economics' ? { machines: [machine], tariff_price_per_kwh: null } : { services: [] };
const load = new Function('document', 'CP', 'brk', '_isOwner', html.slice(from, to) + '\nreturn loadFleetEconomics;')(
  document, { api, formatCurrency: v => `$${Number(v).toFixed(2)}`, toast() {} }, String, true);
(async () => {
  await load();
  const verdict = /<span class="verdict([^"]*)">/.exec(markup);
  console.log(JSON.stringify({ verdict: verdict ? verdict[1].trim() : null }));
})();
"""


def _tone(machine: dict) -> str | None:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(FLEET), json.dumps(machine)],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result["verdict"]


_NO_PRICE = {
    "kind": "worker",
    "machine": "local",
    "verdict": "unknown",
    "monthly_gross": 0.0,
    "monthly_cost": None,
    "monthly_net": None,
    "summary": "local earned 0.00 last month. Without your electricity price CashPilotClub cannot say.",
}


def test_no_price_yet_is_a_prompt_not_a_failure():
    assert _tone(_NO_PRICE) == ""


def test_nothing_measurable_against_a_measured_draw_stays_red():
    machine = {
        **_NO_PRICE,
        "break_even_price_per_kwh": 0.0,
        "summary": "local earned nothing measurable in the last 30 days, so it loses money at any electricity price.",
    }
    assert _tone(machine) == "text-fail"


def test_a_losing_verdict_stays_red():
    machine = {**_NO_PRICE, "verdict": "losing_money", "monthly_gross": 1.0, "monthly_cost": 3.0, "monthly_net": -2.0}
    assert _tone(machine) == "text-fail"
