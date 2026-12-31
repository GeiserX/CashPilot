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
const aligns = [];
const fleetLines = [];
const size = font => Number(font.match(/(\d+)px/)[1]);
const noop = () => {};
const ctx = new Proxy({ direction: job.dir || 'inherit', textAlign: 'start' }, {
  get(target, prop) {
    if (prop === 'fillText') return (s, x, y, maxWidth) => {
      texts.push(String(s));
      aligns.push(target.textAlign);
      if (y === 340) fleetLines.push({ size: size(target.font), width: Math.min(ctx.measureText(s).width, maxWidth ?? Infinity) });
    };
    if (prop === 'measureText') return (s) => ({ width: String(s).length * size(target.font) * 0.5 });
    if (prop === 'createLinearGradient') return () => ({ addColorStop: noop });
    if (prop in target) return target[prop];
    return noop;
  },
  set(target, prop, value) { target[prop] = value; return true; },
});
const text = {
  headline: 'HEAD', month: 'MONTH', sample: 'SAMPLE', tagline: 'TAG',
  fleet: (e, b) => job.fleet || `${e} earners on ${b} boxes`,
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
  out.aligns = aligns;
  out.fleetLines = fleetLines;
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
    # 20.13/36.83 = 54.7%, 9.9 = 26.9%, 6.1 = 16.6%, 0.7 = 1.9% -> other, kept at 5.
    assert got == [
        {"category": "bandwidth", "pct": 55},
        {"category": "mining", "pct": 25},
        {"category": "storage", "pct": 15},
        {"category": "other", "pct": 5},
    ]
    assert _run({"split": {}})["split"] == []
    assert _run({"split": {"weird": 3, "bandwidth": 1}})["split"] == [
        {"category": "bandwidth", "pct": 25},
        {"category": "other", "pct": 75},
    ]


@pytest.mark.parametrize(
    ("balances", "expected"),
    [
        ({"bandwidth": 34, "mining": 33, "storage": 33}, [35, 35, 30]),
        ({"bandwidth": 42, "mining": 32, "storage": 26}, [45, 30, 25]),
        ({"bandwidth": 49, "mining": 49, "storage": 2}, [50, 45, 5]),
        ({"bandwidth": 50, "mining": 50}, [50, 50]),
    ],
)
def test_share_legend_allocates_exactly_one_hundred_percent(balances, expected):
    split = _run({"split": balances})["split"]
    assert [entry["pct"] for entry in split] == expected
    assert sum(expected) == 100
    if balances.get("storage") == 2:
        assert split[-1]["category"] == "other"


def test_sample_fleet_shrinks_only_when_it_would_clip():
    short = _run({"mode": "sample"})["fleetLines"][0]
    assert short["size"] == 76
    polish = _run({"mode": "sample", "fleet": "12 aplikacji zarobkowych na 3 maszynach"})["fleetLines"][0]
    assert 32 <= polish["size"] < 76 and polish["width"] <= 1200 - 2 * 72
    longest = _run({"mode": "sample", "fleet": "X" * 100})["fleetLines"][0]
    assert longest == {"size": 32, "width": 1200 - 2 * 72}


def test_sample_is_the_default_and_says_so():
    for mode in ("sample", None, "anything"):
        got = _run({"mode": mode, "real": REAL})
        assert got["model"]["sample"] is True
        assert "SAMPLE" in got["texts"]
        assert "7 earners on 2 boxes" not in got["texts"]
        assert "cashpilot.club" in got["texts"] and "CashPilot Club" in got["texts"]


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


def test_a_small_positive_share_stays_as_other_after_rounding():
    # 976 + 24: mining is 2.4%, folds into Other, and rounds to 0. Other must stay,
    # or the card says bandwidth is all of it.
    assert _run({"split": {"bandwidth": 976, "mining": 24}})["split"] == [
        {"category": "bandwidth", "pct": 95},
        {"category": "other", "pct": 5},
    ]
    # REAL's depin share (1.9%) is folded, not dropped.
    assert _run({"split": REAL["byCategory"]})["split"][-1] == {"category": "other", "pct": 5}


def test_the_card_draws_left_aligned_text_on_a_right_to_left_page():
    # An Arabic page has dir="rtl"; canvas starts text at "start", so text drawn at
    # PAD would run off the left edge. Every fillText must be left-aligned.
    got = _run({"mode": "range", "real": REAL, "dir": "rtl"})
    assert got["aligns"] and set(got["aligns"]) == {"left"}, got["aligns"]


_APP_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const scenario = process.argv[process.argv.length - 1];
const from = src.indexOf('  // ---- Share card (app/static/js/share_card.js)');
const to = src.indexOf('  async function loadDashboardStats(');
if (from < 0 || to < 0) { console.log(JSON.stringify({ error: 'share section moved' })); process.exit(0); }
const section = src.slice(from, to);
const names = [...section.matchAll(/^  (?:async )?function (\w+)\(/gm)].map((m) => m[1]);

const deferred = () => { let resolve; const p = new Promise((r) => { resolve = r; }); return { p, resolve }; };
const draws = [];
const blobs = [];
const listeners = {};
let mode = 'sample';
const els = {};
const el = (id) => (els[id] ||= {
  id, hidden: id !== 'share-canvas', disabled: false, inert: true, classList: { add() {}, remove() {}, contains() { return false; } },
  getContext: () => ({}), toBlob: (cb) => { blobs.push(id); },
  focus() {}, querySelectorAll: () => [],
});
let apiGate = null;
let fontsGate = null;
const doc = {
  documentElement: { lang: 'en' },
  getElementById: (id) => el(id),
  querySelector: (sel) => {
    if (sel.includes(':checked')) return { value: mode };
    if (sel.includes('[value="sample"]')) return { set checked(v) { if (v) mode = 'sample'; } };
    return null;
  },
  addEventListener: (type, fn) => { (listeners[type] ||= []).push(fn); },
  createElement: () => ({ click() {}, remove() {} }),
  body: { appendChild() {} },
  get fonts() { return { ready: fontsGate ? fontsGate.p : Promise.resolve() }; },
  activeElement: null,
  contains: () => true,
};
class FakeImage { decode() { return Promise.resolve(); } }
const hiddenAtOpen = [];
const env = {
  api: (url) => (apiGate ? apiGate.p : Promise.resolve({})).then(() => (url.includes('deployed') ? [] : { month: 37, total_workers: 2 })),
  _exchangeRates: {},
  t: (k) => k,
  categoryLabel: (c) => c,
  openModal: () => hiddenAtOpen.push(el('share-canvas').hidden),
  document: doc,
  window: { CPShareCard: { model: (m) => ({ mode: m }), draw: (ctx, m) => draws.push(m.mode) } },
  Image: FakeImage,
  URL: { createObjectURL: () => 'blob:x', revokeObjectURL() {} },
  setTimeout,
};
const api = new Function(...Object.keys(env), `${section}\n return { ${names.join(', ')} };`)(...Object.values(env));
const pick = (m) => { mode = m; (listeners.change || []).forEach((fn) => fn({ target: { name: 'share-mode' } })); };
const tick = () => new Promise((r) => setImmediate(r));
const closeShare = () => (listeners['cp-modal-closed'] || []).forEach((fn) => fn({ target: { id: 'share-modal' } }));

(async () => {
  const out = {};
  if (scenario === 'missing' || scenario === 'throws') {
    const card = env.window.CPShareCard;
    env.window.CPShareCard = scenario === 'missing' ? null : { ...card, draw() { throw new Error('draw'); } };
    api.openShareCard();
    await tick();
    const state = () => [el('share-download').disabled, el('share-render-error').hidden, el('share-canvas').hidden];
    out.failed = state();
    await api.downloadShareCard();
    out.blobs = blobs.length;
    env.window.CPShareCard = card;
    await api.renderShareCard();
    out.retried = state();
  } else if (scenario === 'reopen') {
    api.openShareCard();
    await tick();
    pick('range');
    await tick();
    out.personal = [draws.at(-1), el('share-canvas').hidden];
    closeShare();
    fontsGate = deferred();
    api.openShareCard();
    await tick();
    out.pending = [hiddenAtOpen.at(-1), el('share-canvas').hidden, el('share-download').disabled];
    fontsGate.resolve();
    await tick();
    out.ready = [draws.at(-1), el('share-canvas').hidden, el('share-download').disabled];
  } else if (scenario === 'stale') {
    api.openShareCard();
    await tick();
    draws.length = 0;
    apiGate = deferred();
    pick('range');            // waits on the API
    await tick();
    pick('sample');           // finishes first
    await tick(); await tick();
    apiGate.resolve();        // the older range render finishes last
    await tick(); await tick(); await tick();
    out.draws = draws.slice();
    out.final = mode;
  } else if (scenario === 'download') {
    fontsGate = deferred();
    api.openShareCard();
    await tick();
    out.disabledWhileDrawing = el('share-download').disabled === true;
    const done = api.downloadShareCard();
    await tick();
    out.blobsBeforeDraw = blobs.length;
    fontsGate.resolve();
    await done; await tick();
    out.draws = draws.slice();
    out.blobsAfterDraw = blobs.length;
    out.disabledAfter = el('share-download').disabled === true;
  } else if (scenario === 'hang') {
    fontsGate = deferred();   // the web fonts never finish loading
    api.openShareCard();
    await new Promise((r) => setTimeout(r, 3400));
    out.draws = draws.slice();
    out.disabledAfter = el('share-download').disabled === true;
  } else if (scenario === 'close') {
    apiGate = deferred();
    api.openShareCard();
    await tick();
    draws.length = 0;
    pick('range');
    await tick();
    closeShare();
    apiGate.resolve();
    await tick(); await tick(); await tick();
    out.draws = draws.slice();
  }
  console.log(JSON.stringify(out));
})().catch((e) => { console.log(JSON.stringify({ error: String(e && e.stack || e) })); });
"""


def _app(scenario: str) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _APP_HARNESS, str(APP_JS), scenario],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    got = json.loads(out.stdout)
    assert "error" not in got, got
    return got


@pytest.mark.parametrize("scenario", ["missing", "throws"])
def test_failed_share_draw_disables_download_and_retry_clears_error(scenario):
    got = _app(scenario)
    assert got["failed"] == [True, False, True] and got["blobs"] == 0
    assert got["retried"] == [False, True, False]
    assert 'id="share-render-error"' in DASHBOARD.read_text(encoding="utf-8")


def test_reopening_never_exposes_the_previous_personal_preview():
    got = _app("reopen")
    assert got["personal"] == ["range", False]
    assert got["pending"] == [True, True, True]
    assert got["ready"] == ["sample", False, False]


def test_an_older_render_that_finishes_late_does_not_overwrite_the_card():
    # Range waits on the API; Sample is picked meanwhile and draws first. The
    # range render must then draw nothing, or the card and the radio disagree.
    got = _app("stale")
    assert got["final"] == "sample"
    assert got["draws"] == ["sample"], got


def test_download_waits_for_the_first_render():
    # The first open waits for the logo and the fonts. A click on Download then
    # must not save the blank canvas: the button is off, and a call waits.
    got = _app("download")
    assert got["disabledWhileDrawing"] is True
    assert got["blobsBeforeDraw"] == 0
    assert got["draws"] == ["sample"] and got["blobsAfterDraw"] == 1
    assert got["disabledAfter"] is False


def test_fonts_that_never_load_do_not_hold_the_card_back():
    # The fonts come from Google Fonts. On a box that blocks it, document.fonts.ready
    # can wait for the network timeout; the card draws in the fallback font after 3 s.
    got = _app("hang")
    assert got["draws"] == ["sample"], got
    assert got["disabledAfter"] is False


def test_closing_the_modal_drops_a_render_in_flight():
    got = _app("close")
    assert got["draws"] == [], got


def test_the_share_modal_is_a_dialog_kept_out_of_tab_order_while_closed():
    html = DASHBOARD.read_text(encoding="utf-8")
    overlay = html[html.index('id="share-modal"') - 40 :]
    overlay = overlay[: overlay.index('class="modal-header"')]
    assert 'id="share-modal" inert' in overlay
    assert 'role="dialog"' in overlay and 'aria-modal="true"' in overlay
    assert 'aria-labelledby="share-title"' in overlay
    assert 'id="share-download"' in html
