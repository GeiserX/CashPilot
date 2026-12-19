"""The threat-model page shows when CI last verified each control.

docs/javascripts/verified-stamps.js fills in "last verified <date>" from the
site's verified.json. The docs use navigation.instant, so the script runs once
on the first page a reader opens. A reader who opened another page first and
then went to the threat model kept "not yet verified" for every control. The
script now updates on each page change (document$) and still runs on a full
page load without it.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "docs/javascripts/verified-stamps.js"

# A small stand-in for the browser: a page whose path and stamp nodes change,
# an optional document$ that replays the current page to each subscriber (as
# the theme's does), and a fetch that serves verified.json.
_HARNESS = r"""
const fs = require('fs');
const vm = require('vm');
const [file, raw] = process.argv.slice(1);
const opts = JSON.parse(raw);
const page = { path: opts.first, nodes: [] };
const stamp = () => ({ attr: 'socket-proxy', textContent: 'not yet verified',
  getAttribute(name) { return name === 'data-verified-control' ? this.attr : null; } });
if (opts.first.includes('/threat-model/')) page.nodes = [stamp()];
const fetched = [];
const subscribers = [];
const listeners = {};
const window = { location: { get pathname() { return page.path; } } };
if (opts.instant) window.document$ = { subscribe(fn) { subscribers.push(fn); fn(); } };
const document = {
  readyState: opts.readyState,
  querySelectorAll(sel) { return sel === '[data-verified-control]' ? page.nodes : []; },
  addEventListener(name, fn) { (listeners[name] = listeners[name] || []).push(fn); },
};
const fetch = (url) => {
  fetched.push(url);
  return Promise.resolve({ ok: true, json: () => Promise.resolve(
    { 'socket-proxy': { passed: true, verified_at: '2026-12-01' } }) });
};
vm.runInNewContext(fs.readFileSync(file, 'utf8'), { window, document, fetch });
const settle = () => new Promise((r) => setTimeout(r, 0));
(async () => {
  await settle();
  (listeners.DOMContentLoaded || []).forEach((fn) => fn());
  await settle();
  if (opts.then) {
    page.path = opts.then;
    page.nodes = [stamp()];
    subscribers.forEach((fn) => fn());
    await settle();
  }
  console.log(JSON.stringify({ fetched, stamps: page.nodes.map((n) => n.textContent) }));
})();
"""


def _run(**opts) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    opts.setdefault("readyState", "complete")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(SCRIPT), json.dumps(opts)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


def test_stamps_fill_in_after_an_instant_navigation_to_the_threat_model():
    result = _run(instant=True, first="/CashPilot/", then="/CashPilot/es/threat-model/")
    assert result["stamps"] == ["last verified 2026-12-01"]
    assert result["fetched"] == ["/CashPilot/verified.json"]


def test_stamps_fill_in_when_the_threat_model_is_the_first_page():
    result = _run(instant=True, first="/CashPilot/threat-model/")
    assert result["stamps"] == ["last verified 2026-12-01"]


@pytest.mark.parametrize("ready_state", ["loading", "complete"])
def test_stamps_fill_in_on_a_full_page_load_without_instant_navigation(ready_state):
    result = _run(instant=False, first="/CashPilot/threat-model/", readyState=ready_state)
    assert result["stamps"] == ["last verified 2026-12-01"]
    assert result["fetched"] == ["/CashPilot/verified.json"]


def test_other_pages_never_fetch_the_stamps():
    assert _run(instant=True, first="/CashPilot/")["fetched"] == []
