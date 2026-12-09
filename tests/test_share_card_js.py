"""The dashboard's share card (app/static/js/share_card.js).

The Share button draws a 1200x630 PNG in the browser for a post. Sample numbers
are the default; the user's own numbers are an opt-in, and then only a rounded
range or percentages, never an exact amount or a name. These tests run the real
file in node against a canvas context that records what it is told to write.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import main

ROOT = Path(__file__).resolve().parents[1]
CARD_JS = ROOT / "app/static/js/share_card.js"
APP_JS = ROOT / "app/static/js/app.js"
DASHBOARD = ROOT / "app/templates/dashboard.html"

_HARNESS = r"""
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
    if (prop === 'fillText') return (s) => texts.push(String(s));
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
const out = {};
if (job.buckets) out.buckets = job.buckets.map((v) => C.bucket(v));
if (job.split) out.split = C.split(job.split);
if (job.mode !== undefined) {
  const m = C.model(job.mode, job.real);
  out.model = m;
  C.draw(ctx, m, text, null);
  out.texts = texts;
}
out.size = [C.W, C.H];
console.log(JSON.stringify(out));
"""


def _run(job: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(CARD_JS), json.dumps(job)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


REAL = {
    "monthUsd": 37.42,
    "earners": 7,
    "boxes": 2,
    "byCategory": {"bandwidth": 20.13, "mining": 9.9, "depin": 0.7, "storage": 6.1},
}


def test_the_card_is_1200_by_630():
    assert _run({})["size"] == [1200, 630]


def test_amounts_fall_into_fixed_ranges():
    got = _run({"buckets": [0, -3, None, 4.99, 5, 37.42, 99.99, 100, 4999, 5000, 123456]})["buckets"]
    assert got == [
        {"low": 0, "high": 5},
        {"low": 0, "high": 5},
        {"low": 0, "high": 5},
        {"low": 0, "high": 5},
        {"low": 5, "high": 10},
        {"low": 25, "high": 50},
        {"low": 50, "high": 100},
        {"low": 100, "high": 250},
        {"low": 2500, "high": 5000},
        {"low": 5000, "high": None},
        {"low": 5000, "high": None},
    ]


def test_the_split_rounds_to_five_and_folds_small_shares_into_other():
    got = _run({"split": REAL["byCategory"]})["split"]
    # 20.13/36.83 = 54.7%, 9.9 = 26.9%, 6.1 = 16.6%, 0.7 = 1.9% -> other.
    assert got == [
        {"category": "bandwidth", "pct": 55},
        {"category": "mining", "pct": 25},
        {"category": "storage", "pct": 15},
    ]
    assert _run({"split": {}})["split"] == []
    assert _run({"split": {"weird": 3, "bandwidth": 1}})["split"] == [
        {"category": "bandwidth", "pct": 25},
        {"category": "other", "pct": 75},
    ]


def test_sample_is_the_default_and_says_so():
    for mode in ("sample", None, "anything"):
        got = _run({"mode": mode, "real": REAL})
        assert got["model"]["sample"] is True
        assert "SAMPLE" in got["texts"]
        assert "7 earners on 2 boxes" not in got["texts"]
        assert "cashpilot.club" in got["texts"] and "CashPilotClub" in got["texts"]


def test_a_real_range_never_shows_the_exact_amount():
    got = _run({"mode": "range", "real": REAL})
    assert got["model"]["sample"] is False and "SAMPLE" not in got["texts"]
    assert "$25–$50" in got["texts"]
    joined = " ".join(got["texts"])
    assert "37.42" not in joined and "37" not in joined.replace("$25–$50", "")
    assert "7 earners on 2 boxes" in got["texts"]


def test_percent_mode_shows_no_money_at_all():
    got = _run({"mode": "percent", "real": REAL})
    assert got["model"]["range"] is None
    assert not any("$" in s for s in got["texts"])
    assert "bandwidth 55%" in got["texts"]


def test_the_dashboard_offers_it_as_a_button_and_starts_on_sample():
    html = DASHBOARD.read_text(encoding="utf-8")
    assert 'data-action="openShareCard"' in html
    assert '<input type="radio" name="share-mode" value="sample" checked>' in html
    assert "/static/js/share_card.js" in html
    src = APP_JS.read_text(encoding="utf-8")
    opener = src[src.index("  function openShareCard(") :]
    opener = opener[: opener.index("\n  }\n")]
    assert "sample.checked = true" in opener and "_shareReal = null" in opener
    # The PNG is saved by the user, never sent: no request in the card's code.
    card = CARD_JS.read_text(encoding="utf-8")
    assert "fetch(" not in card and "XMLHttpRequest" not in card and "api(" not in card


def test_a_deployed_row_without_a_category_label_takes_the_catalogs():
    worker = {
        "id": 7,
        "name": "nas",
        "status": "online",
        "url": "http://192.168.50.100:8081",
        "system_info": json.dumps({"docker_available": True}),
        "containers": json.dumps([{"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running"}]),
        "apps": "[]",
    }

    @asynccontextmanager
    async def _noop_lifespan(app):
        yield

    with (
        patch.object(main.app.router, "lifespan_context", _noop_lifespan),
        patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "owner", "r": "owner"}),
        patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[worker]),
        patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_custom_images", new_callable=AsyncMock, return_value={}),
        TestClient(main.app, raise_server_exceptions=False) as client,
    ):
        resp = client.get("/api/services/deployed")
    assert resp.status_code == 200, resp.text
    row = next(r for r in resp.json() if r["slug"] == "honeygain")
    assert row["category"] == "bandwidth"
