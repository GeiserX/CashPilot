"""The dashboard and its share card show no expected or typical earnings.

What a service pays changes too often for any figure we could state ahead of
time to stay true. So before the first reading the money cards keep their empty
state ("Nothing collected yet"), the earnings summary carries no estimate, and
the share card draws money only from a real reading: never a sample amount, and
never a range before anything has been read.
"""

from __future__ import annotations

import asyncio
import json
import re
import shutil
import subprocess
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"
CARD_JS = ROOT / "app/static/js/share_card.js"
DASHBOARD = ROOT / "app/templates/dashboard.html"

# A key that names an estimate of what the user will earn.
ESTIMATE = re.compile(r"expected|estimate", re.IGNORECASE)


def _keys(value, path=""):
    if isinstance(value, dict):
        for key, inner in value.items():
            yield f"{path}.{key}"
            yield from _keys(inner, f"{path}.{key}")
    elif isinstance(value, list):
        for i, inner in enumerate(value):
            yield from _keys(inner, f"{path}[{i}]")


def _summary(earnings: list[dict]) -> dict:
    from app.main import api_earnings_summary

    # Services the catalog gives a monthly range, deployed and running.
    deployed = [{"slug": "honeygain"}, {"slug": "earnapp"}]
    with (
        patch("app.main._require_reader", return_value=None),
        patch(
            "app.main.database.get_earnings_dashboard_summary",
            new_callable=AsyncMock,
            return_value={"total": 0.0, "today": 0.0, "month": 0.0},
        ),
        patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=earnings),
        patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployed),
        patch(
            "app.main._get_all_worker_containers",
            new_callable=AsyncMock,
            return_value=[{"slug": d["slug"], "status": "running"} for d in deployed],
        ),
        patch("app.main._node_totals", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.get_confirmed_payout_totals", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.count_unpriced_confirmed_payouts", new_callable=AsyncMock, return_value=0),
    ):
        return asyncio.run(api_earnings_summary(MagicMock()))


def test_the_empty_summary_carries_no_estimate():
    body = _summary([])
    assert body["has_readings"] is False
    named = [k for k in _keys(body) if ESTIMATE.search(k)]
    assert not named, f"the earnings summary carries an estimate before the first reading: {named}"


def test_the_summary_with_readings_carries_no_estimate():
    body = _summary([{"platform": "honeygain", "balance": 1.25, "currency": "USD", "date": "2026-12-01"}])
    assert body["has_readings"] is True
    assert not [k for k in _keys(body) if ESTIMATE.search(k)]


def test_the_dashboard_has_no_estimate_slot_or_string():
    found = []
    for path in (DASHBOARD, APP_JS):
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if re.search(r"expected_month|month-expected|app\.stats\.expected", line):
                found.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()[:120]}")
    assert not found, "the dashboard shows an earnings estimate again:\n" + "\n".join(found)
    for path in sorted((ROOT / "app/i18n").glob("*.json")):
        keys = json.loads(path.read_text(encoding="utf-8"))
        assert not [k for k in keys if k.startswith("app.stats.expected")], path.name


_CARD = r"""
const vm = require('vm');
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const window = {};
vm.runInNewContext(src, { window, Number, Math, Object });
const C = window.CPShareCard;
const job = JSON.parse(process.argv[process.argv.length - 1]);
const texts = [];
const noop = () => {};
const ctx = new Proxy({}, {
  get(target, prop) {
    if (prop === 'fillText') return (s) => { texts.push(String(s)); };
    if (prop === 'measureText') return (s) => ({ width: String(s).length * 10 });
    if (prop === 'createLinearGradient') return () => ({ addColorStop: noop });
    if (prop in target) return target[prop];
    return noop;
  },
  set(target, prop, value) { target[prop] = value; return true; },
});
const text = {
  headline: 'HEAD', month: 'MONTH', sample: 'SAMPLE', tagline: 'TAG',
  fleet: (e, b) => `${e} earners on ${b} boxes`,
  category: (c) => c, money: (v) => `$${v}`, percent: (n) => `${n}%`,
};
const m = C.model(job.mode, job.real);
C.draw(ctx, m, text, null);
console.log(JSON.stringify({ model: m, texts }));
"""


def _node() -> str:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    return node


def _card(mode: str, real: dict | None) -> dict:
    out = subprocess.run(
        [_node(), "-e", _CARD, str(CARD_JS), json.dumps({"mode": mode, "real": real})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


def _money(texts: list[str]) -> list[str]:
    return [s for s in texts if "$" in s or s == "MONTH"]


def test_the_sample_card_draws_no_amount():
    got = _card("sample", None)
    assert got["model"]["sample"] is True
    assert got["model"]["range"] is None
    assert not _money(got["texts"]), got["texts"]


def test_the_range_card_draws_no_amount_before_the_first_reading():
    got = _card("range", {"monthUsd": None, "earners": 3, "boxes": 1, "byCategory": {}})
    assert got["model"]["range"] is None
    assert not _money(got["texts"]), got["texts"]
    assert "3 earners on 1 boxes" in got["texts"]


def test_a_real_reading_of_zero_is_still_a_reading():
    got = _card("range", {"monthUsd": 0, "earners": 3, "boxes": 1, "byCategory": {}})
    assert got["model"]["range"] == {"low": 0, "high": 5}


_REAL = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const head = '  async function _shareRealData(';
const from = src.indexOf(head);
if (from < 0) { console.log(JSON.stringify({ error: 'moved' })); process.exit(0); }
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4);
const summary = JSON.parse(process.argv[process.argv.length - 1]);
const api = async (path) => (path === '/api/earnings/summary' ? summary
  : path === '/api/fleet/summary' ? { total_workers: 1 } : []);
const read = new Function('api', '_shareUsd', `${body}; return _shareRealData;`)(api, (v) => v);
read().then((r) => console.log(JSON.stringify(r)));
"""


def _real(summary: dict) -> dict:
    out = subprocess.run(
        [_node(), "-e", _REAL, str(APP_JS), json.dumps(summary)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    got = json.loads(out.stdout)
    assert "error" not in got, got
    return got


def test_the_dashboard_hands_the_card_no_month_before_the_first_reading():
    assert _real({"has_readings": False, "month": 0})["monthUsd"] is None
    assert _real({"has_readings": True, "month": 12.5})["monthUsd"] == 12.5
    assert _real({"has_readings": True, "month": 0})["monthUsd"] == 0
