"""The static web demo (scripts/ui_demo_export.mjs) on what a visitor meets.

The export runs on a seeded instance and writes demo.js, demo.css and
api.json for cashpilot.club/demo/. Several things there are easy to lose on the
next export, so they are checked here by running the real code:

- API answers keep their status codes from capture through replay;
- a catalog dashboard on the user's own machine (Storj on localhost:14002)
  must not become a link on a public page, where it would open a port on the
  visitor's machine;
- the 30-day usage view asked for before a box is picked answers with the box
  the 7-day view starts on, instead of "Not part of the demo";
- the demo says changes to the sample data are not saved (the currency choice
  is kept in the browser, so "nothing is saved" was false), and hides Sign out.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
EXPORT = ROOT / "scripts" / "ui_demo_export.mjs"

# Imports the exporter (Playwright loads only inside its main) and runs
# demo.js in a sandbox with just enough of a page around it. The path goes in
# the environment: as an argument it would be process.argv[1], which the
# exporter takes as being run directly.
_HARNESS = r"""
const vm = require('node:vm');
const { pathToFileURL } = require('node:url');
(async () => {
  const mod = await import(pathToFileURL(process.env.DEMO_EXPORT).href);
  const out = {};

  out.dropped = mod.dropLoopbackDashboards({
    '/api/services/storj': { cashout: { dashboard_url: 'http://localhost:14002' } },
    '/api/services/deployed': [
      { slug: 'sia', cashout: { dashboard_url: 'http://127.0.0.1:9980/wallet' } },
      { slug: 'bee', cashout: { dashboard_url: 'http://[::1]:1633' } },
      { slug: 'honeygain', cashout: { dashboard_url: 'https://dashboard.honeygain.com/' } },
      { slug: 'odd', cashout: { dashboard_url: 'not a url' } },
    ],
    '/api/other': { dashboard_url: 'http://localhost:1' },
  });

  // Playwright exposes ok and status as methods, unlike the browser's fetch.
  const capture = (status, body) => mod.apiAnswer({
    ok: () => status >= 200 && status < 300,
    status: () => status,
  }, body);
  // A reply as Playwright gives it, with a body that may not be JSON.
  const reply = (status, text) => ({
    ok: () => status >= 200 && status < 300,
    status: () => status,
    json: async () => JSON.parse(text),
  });
  out.captured = {};
  out.problems = [];
  for (const [key, status, text] of [
    ['/api/usage?days=7', 500, 'Internal Server Error'],
    ['/api/broken', 502, '{"detail": "down"}'],
    ['/api/plain', 200, 'not json'],
    ['/api/fine', 200, '{"ok": true}'],
  ]) await mod.captureApi(reply(status, text), key, out.captured, out.problems, '/');

  const bundle = {
    '/api/usage?days=7': capture(200, { worker_id: 2, points: [1] }),
    '/api/usage?days=30&worker_id=2': { worker_id: 2, points: [1, 2, 3] },
    '/api/pending': capture(202, { pending: true }),
    '/api/earnings/daily?days=7': capture(403, { detail: 'no' }),
  };
  const origin = 'https://demo.test';
  const notices = [];
  const listeners = {};
  const el = () => ({ setAttribute() {}, classList: { add() {}, remove() {} }, set textContent(t) { notices.push(t); } });
  const document = {
    currentScript: { dataset: { prefix: '/demo/', now: String(Date.UTC(2026, 11, 10)) } },
    addEventListener(type, fn) { listeners[type] = fn; },
    getElementById() { return null; },
    createElement: el,
    body: { appendChild() {}, prepend(bar) { out.banner = bar.innerHTML; } },
  };
  const ctx = {
    document, URL, Response, setTimeout, clearTimeout, Date,
    location: { href: origin + '/demo/', origin },
    fetch: async (input) => {
      const url = new URL(input, origin);
      if (url.pathname === '/demo/api.json') return new Response(JSON.stringify(bundle), { status: 200 });
      return new Response('', { status: 599 });
    },
  };
  ctx.window = ctx;
  vm.runInNewContext(mod.DEMO_JS, ctx);
  listeners.DOMContentLoaded();

  const call = async (path, init) => {
    const r = await ctx.window.fetch(path, init);
    return { status: r.status, body: await r.json() };
  };
  out.usage7 = await call('/api/usage?days=7');
  out.pending = await call('/api/pending');
  out.usage30 = await call('/api/usage?days=30');
  out.usage90 = await call('/api/usage?days=90');
  out.refused = await call('/api/earnings/daily?days=7');
  out.post = await call('/api/collect', { method: 'POST' });
  out.notices = notices;
  out.css = mod.DEMO_CSS;
  console.log(JSON.stringify(out));
})().catch((e) => { console.log(JSON.stringify({ error: String(e && e.stack || e) })); });
"""


@pytest.fixture(scope="module")
def run() -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
        env={**os.environ, "DEMO_EXPORT": str(EXPORT)},
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_a_dashboard_on_the_visitors_own_machine_is_not_linked(run):
    dropped = run["dropped"]
    assert dropped["/api/services/storj"]["cashout"]["dashboard_url"] is None
    urls = {s["slug"]: s["cashout"]["dashboard_url"] for s in dropped["/api/services/deployed"]}
    assert urls == {
        "sia": None,
        "bee": None,
        "honeygain": "https://dashboard.honeygain.com/",
        "odd": "not a url",
    }
    # Only a service's cashout link is a link the dashboard renders.
    assert dropped["/api/other"]["dashboard_url"] == "http://localhost:1"


def test_the_30_day_usage_view_before_a_box_is_picked_answers(run):
    assert run["usage30"] == {"status": 200, "body": {"worker_id": 2, "points": [1, 2, 3]}}
    # A view the export never read is still refused, not guessed.
    assert run["usage90"]["status"] == 404


def test_successful_answers_keep_their_status_and_body(run):
    assert run["usage7"] == {"status": 200, "body": {"worker_id": 2, "points": [1]}}
    assert run["pending"] == {"status": 202, "body": {"pending": True}}


def test_a_refusal_the_export_recorded_stays_a_refusal(run):
    assert run["refused"] == {"status": 403, "body": {"detail": "no"}}


def test_the_demo_says_changes_to_sample_data_are_not_saved(run):
    assert run["post"]["status"] == 403
    for text in (run["post"]["body"]["detail"], run["notices"][-1], run["banner"]):
        assert "Changes to the sample data are not saved." in text
        assert "Nothing you do" not in text


def test_the_demo_hides_sign_out(run):
    hidden = run["css"].split("{ display: none !important; }")[0]
    assert 'form[action="/logout"]' in hidden
    assert ".avatar-dropdown-divider" in hidden


def test_a_server_error_is_reported_even_when_its_body_is_not_json(run):
    assert run["problems"] == ["/: /api/usage?days=7 answered 500", "/: /api/broken answered 502"]
    # A JSON error is kept with its status; a body that is not JSON is left out.
    assert run["captured"] == {
        "/api/broken": {"__status": 502, "body": {"detail": "down"}},
        "/api/fine": {"ok": True},
    }
