"""The ratings page reports coverage separately from published findings."""

import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]


def test_ratings_load_the_published_summary():
    assert 'id="earner-image-summary"' in (ROOT / "docs/ratings.md").read_text()
    assert '"javascripts/earner-image-summary.js"' in (ROOT / "zensical.toml").read_text()


@pytest.mark.skipif(not shutil.which("node"), reason="node is not installed")
def test_ratings_summary_handles_navigation_and_incomplete_reports():
    subprocess.run(
        ["node", "-e", HARNESS],
        cwd=ROOT,
        check=True,
        timeout=30,
    )


HARNESS = r"""
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const script = fs.readFileSync("docs/javascripts/earner-image-summary.js", "utf8");
const counts = {CRITICAL: 1, HIGH: 2, MEDIUM: 3, LOW: 4, UNKNOWN: 0};
const covered = {packages_found: true, counts};
const report = {schema: 1, scanned_at: "2026-12-01T14:00:00Z", image_count: 3,
  images: [covered, covered, {packages_found: false, counts}]};
let navigate, node, response, requests = [];
const window = {location: {pathname: "/CashPilot/"},
  document$: {subscribe(fn) { navigate = fn; fn(); }}};
const document = {getElementById(id) { return id === "earner-image-summary" ? node : null; }};
async function fetch(url) {
  requests.push(url);
  return {ok: response !== null, json: async () => response};
}
vm.runInNewContext(script, {document, window, fetch});
assert.deepEqual(requests, []);
async function render(data) {
  node = {textContent: "unavailable"};
  response = data;
  navigate();
  await new Promise(resolve => setImmediate(resolve));
  return node.textContent;
}
(async () => {
  window.location.pathname = "/CashPilot/pt-BR/ratings/";
  const text = await render(report);
  assert.deepEqual(requests, ["/CashPilot/earner-image-scan.json"]);
  assert.match(text, /2026-12-01/);
  assert.match(text, /2 of 3/);
  assert.match(text, /2 critical, 4 high, 6 medium, 8 low, 0 unknown/);
  window.location.pathname = "/CashPilot/ratings/";
  assert.match(await render({...report, image_count: 1, images: [{packages_found: false}]}),
    /No packages/);
  assert.equal(requests.at(-1), "/CashPilot/earner-image-scan.json");
  for (const invalid of [null, {...report, schema: 2}, {...report, image_count: 4},
      {...report, scanned_at: "invalid"}, {...report, images: [covered, covered, {}]},
      {...report, images: [covered, covered, {...covered, counts: {...counts, HIGH: -1}}]}]) {
    assert.equal(await render(invalid), "unavailable");
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
